// Origin: 67e898f19ad57961eed903c74ffce6e972224412ff83b79b9239c36afdc22d1a
// Origin: 96dbd637ea1939156b6f4a7415d68755fb5c07801949a803045468c227f2e576
// Origin: 65415afa2ed284477a3bcf96e9402201eeeb625b91507199ef8f725616ca10fe
// Origin: aa8012929c7d3808296dfa48e333918fd99db1689ad330f5d3984173f2fa9de0
//! Type and shape inference (026 FR-120), from the format's inference context and its helpers.
//!
//! An inference function reads its node through an [`InferenceContext`]: the types of its inputs, the data of those
//! that are constant or whose data the inference propagated, its attributes and its subgraphs; and it writes the
//! element type and the shape of each output. [`infer`] runs the functions over a graph in topological order and
//! merges what they write with the types the file declares; [`data_propagation`] carries the data of shapes through
//! the operators that compute shapes, and [`symbolic`] has the arithmetic of named dimensions.

pub mod bodies;
pub mod builders;
pub mod data_propagation;
pub mod function;
pub mod infer;
pub mod parser;
pub mod symbolic;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod contrib_bert_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod contrib_general_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod contrib_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod controlflow_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod function_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod math_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod nn_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tensor_reshape_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tensor_split_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tensor_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::borrow::Cow;
use std::fmt;

pub use data_propagation::{DataPropagationContext, ShapeData, ShapeValue};
pub use infer::{InferenceError, add_default_attributes, infer_model, infer_model_with_symbols};
pub use symbolic::{broadcast, merge_shape};
use symbolic::{fail, fail_type};

use crate::model::{AttrValue, Attribute, Graph, Node, ValueType};
use crate::tensor::{DataType, Dim};

/// The kind of a failure of inference, which the original puts before its message: `fail_shape_inference` raises a
/// failure of shape, `fail_type_inference` one of type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// `[ShapeInferenceError]`.
    Shape,
    /// `[TypeInferenceError]`.
    Type,
}

impl FailureKind {
    /// The name the original writes between brackets before the message.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            FailureKind::Shape => "ShapeInferenceError",
            FailureKind::Type => "TypeInferenceError",
        }
    }
}

/// Why an inference function refuses a node: the kind and the message of the original's failure. It displays as the
/// original's (`[ShapeInferenceError] Incompatible dimensions`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceFailure {
    /// The kind the original raises this failure with.
    pub kind: FailureKind,
    /// The original's message, without its kind.
    pub message: String,
}

impl fmt::Display for InferenceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.kind.label(), self.message)
    }
}

/// The inference function of a schema.
pub type InferenceFn = fn(&mut InferenceContext<'_, '_>) -> Result<(), InferenceFailure>;

/// The data propagation function of a schema.
pub type DataPropagationFn = fn(&mut DataPropagationContext<'_>) -> Result<(), InferenceFailure>;

/// What inference knows of a value: its element type and its shape, each when known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeInfo {
    /// Element type.
    pub elem: Option<DataType>,
    /// Shape; `None` when not even the rank is known.
    pub shape: Option<Vec<Dim>>,
}

impl TypeInfo {
    /// The type of a value of a graph.
    #[must_use]
    pub fn of(t: &ValueType) -> TypeInfo {
        TypeInfo { elem: Some(t.dtype), shape: t.shape.as_ref().map(|s| s.dims().to_vec()) }
    }
}

/// The data of a constant input: its element type, its dimensions and its elements little-endian.
#[derive(Clone, Debug, PartialEq)]
pub struct ConstData<'a> {
    /// Element type.
    pub dtype: DataType,
    /// Dimensions.
    pub dims: Vec<usize>,
    /// Elements.
    pub bytes: Cow<'a, [u8]>,
}

impl ConstData<'_> {
    /// Number of elements.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len() / self.dtype.size()
    }

    /// Whether it has no elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The elements as integers, for an integer type.
    #[must_use]
    pub fn ints(&self) -> Option<Vec<i64>> {
        let n = self.dtype.size();
        let chunks = self.bytes.chunks_exact(n);
        Some(match self.dtype {
            DataType::I64 => {
                chunks.map(|c| i64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect()
            }
            DataType::I32 => chunks
                .map(|c| i64::from(i32::from_le_bytes(c.try_into().unwrap_or([0; 4]))))
                .collect(),
            _ => return None,
        })
    }

    /// The elements as `f64`, for a number type.
    #[must_use]
    pub fn numbers(&self) -> Option<Vec<f64>> {
        let n = self.dtype.size();
        let chunks = self.bytes.chunks_exact(n);
        Some(match self.dtype {
            DataType::F32 => chunks
                .map(|c| f64::from(f32::from_le_bytes(c.try_into().unwrap_or([0; 4]))))
                .collect(),
            DataType::F64 => {
                chunks.map(|c| f64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect()
            }
            DataType::I64 | DataType::I32 => self.ints()?.into_iter().map(|v| v as f64).collect(),
            DataType::I16 => chunks
                .map(|c| f64::from(i16::from_le_bytes(c.try_into().unwrap_or([0; 2]))))
                .collect(),
            _ => return None,
        })
    }
}

/// Infers the outputs of a subgraph of a node from the types of its inputs.
pub trait GraphInferencer<'a> {
    /// The types of the outputs of a subgraph of the node, given the types of its inputs (`None` for one the node
    /// does not know).
    ///
    /// # Errors
    ///
    /// [`InferenceFailure`] when the subgraph's inference fails.
    fn infer(
        &mut self,
        graph: &'a Graph,
        inputs: &[Option<TypeInfo>],
    ) -> Result<Vec<Option<TypeInfo>>, InferenceFailure>;
}

/// The node an inference function reads and the outputs it writes.
pub struct InferenceContext<'a, 'g> {
    pub(crate) node: &'a Node,
    pub(crate) inputs: Vec<Option<TypeInfo>>,
    pub(crate) data: Vec<Option<ConstData<'a>>>,
    pub(crate) symbolic: Vec<Option<ShapeData>>,
    pub(crate) outputs: Vec<TypeInfo>,
    pub(crate) graphs: &'g mut dyn GraphInferencer<'a>,
    pub(crate) names: Vec<Option<&'a str>>,
}

impl fmt::Debug for InferenceContext<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InferenceContext")
            .field("node", &self.node.label())
            .field("inputs", &self.inputs)
            .field("outputs", &self.outputs)
            .finish_non_exhaustive()
    }
}

impl<'a, 'g> InferenceContext<'a, 'g> {
    /// A context for a node.
    pub fn new(
        node: &'a Node,
        inputs: Vec<Option<TypeInfo>>,
        data: Vec<Option<ConstData<'a>>>,
        symbolic: Vec<Option<ShapeData>>,
        graphs: &'g mut dyn GraphInferencer<'a>,
    ) -> InferenceContext<'a, 'g> {
        let outputs = vec![TypeInfo::default(); node.outputs.len()];
        InferenceContext { node, inputs, data, symbolic, outputs, graphs, names: Vec::new() }
    }

    /// The outputs the function wrote.
    #[must_use]
    pub fn into_outputs(self) -> Vec<TypeInfo> {
        self.outputs
    }

    /// The node.
    #[must_use]
    pub fn node(&self) -> &'a Node {
        self.node
    }

    /// Number of inputs, missing optional ones included.
    #[must_use]
    pub fn num_inputs(&self) -> usize {
        self.node.inputs.len()
    }

    /// Number of outputs.
    #[must_use]
    pub fn num_outputs(&self) -> usize {
        self.node.outputs.len()
    }

    /// Whether the node gives input `i`.
    #[must_use]
    pub fn has_input(&self, i: usize) -> bool {
        self.node.inputs.get(i).is_some_and(Option::is_some)
    }

    /// Whether the node writes output `i`.
    #[must_use]
    pub fn has_output(&self, i: usize) -> bool {
        self.node.outputs.get(i).is_some_and(Option::is_some)
    }

    /// The type of input `i`, when the node gives it and its type is known.
    #[must_use]
    pub fn input_type(&self, i: usize) -> Option<&TypeInfo> {
        self.inputs.get(i).and_then(Option::as_ref)
    }

    /// The data of input `i`: a constant, or data the inference propagated with every size known.
    #[must_use]
    pub fn input_data(&self, i: usize) -> Option<ConstData<'_>> {
        if let Some(d) = self.data.get(i).and_then(Option::as_ref) {
            return Some(d.clone());
        }
        self.symbolic.get(i).and_then(Option::as_ref).and_then(ShapeData::to_const)
    }

    /// The data of input `i` as 64-bit integers, as the format's `ParseData<int64_t>` reads it.
    ///
    /// # Errors
    ///
    /// Data of another type.
    pub fn input_ints(&self, i: usize) -> Result<Option<Vec<i64>>, InferenceFailure> {
        let Some(d) = self.input_data(i) else { return Ok(None) };
        if d.dtype != DataType::I64 {
            let name = self.names.get(i).copied().flatten().unwrap_or("");
            return Err(fail(format!(
                "ParseData type mismatch for tensor: {name}. Expected:int64 Actual:{}",
                d.dtype.name()
            )));
        }
        Ok(d.ints())
    }

    /// The context with the names of the node's inputs, for the messages that name a tensor.
    #[must_use]
    pub fn with_names(mut self, names: Vec<Option<&'a str>>) -> InferenceContext<'a, 'g> {
        self.names = names;
        self
    }

    /// The data of shapes inference propagated to input `i`.
    #[must_use]
    pub fn symbolic_input(&self, i: usize) -> Option<&ShapeData> {
        self.symbolic.get(i).and_then(Option::as_ref)
    }

    /// The attribute of a name.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&'a Attribute> {
        self.node.attribute(name)
    }

    /// An integer attribute, or `default`.
    #[must_use]
    pub fn attr_int(&self, name: &str, default: i64) -> i64 {
        self.attribute(name).and_then(Attribute::as_int).unwrap_or(default)
    }

    /// A float attribute, or `default`.
    #[must_use]
    pub fn attr_float(&self, name: &str, default: f32) -> f32 {
        self.attribute(name).and_then(Attribute::as_float).unwrap_or(default)
    }

    /// A list of integers attribute.
    #[must_use]
    pub fn attr_ints(&self, name: &str) -> Option<Vec<i64>> {
        self.attribute(name).and_then(Attribute::as_ints).map(<[i64]>::to_vec)
    }

    /// A string attribute.
    #[must_use]
    pub fn attr_string(&self, name: &str) -> Option<String> {
        self.attribute(name)
            .and_then(Attribute::as_string)
            .map(|s| String::from_utf8_lossy(s).into_owned())
    }

    /// A required integer attribute.
    ///
    /// # Errors
    ///
    /// The attribute is missing or not an integer.
    pub fn required_int(&self, name: &str) -> Result<i64, InferenceFailure> {
        let a = self
            .attribute(name)
            .ok_or_else(|| fail(format!("Required attribute '{name}' is missing")))?;
        a.as_int().ok_or_else(|| fail(format!("Required attribute '{name}' must be an integer")))
    }

    /// The subgraph of a graph attribute.
    #[must_use]
    pub fn graph_attribute(&self, name: &str) -> Option<&'a Graph> {
        match self.attribute(name).map(|a| &a.value) {
            Some(AttrValue::Graph(g)) => Some(g),
            _ => None,
        }
    }

    /// Infers the outputs of a subgraph from the types of its inputs.
    ///
    /// # Errors
    ///
    /// The subgraph's inference fails.
    pub fn infer_subgraph(
        &mut self,
        graph: &'a Graph,
        inputs: &[Option<TypeInfo>],
    ) -> Result<Vec<Option<TypeInfo>>, InferenceFailure> {
        self.graphs.infer(graph, inputs)
    }

    /// The output `i` to write.
    pub fn output(&mut self, i: usize) -> &mut TypeInfo {
        &mut self.outputs[i]
    }

    /// Whether input `i` has a type with a shape.
    #[must_use]
    pub fn has_input_shape(&self, i: usize) -> bool {
        self.input_type(i).is_some_and(|t| t.shape.is_some())
    }

    /// Whether the first `n` inputs have shapes.
    #[must_use]
    pub fn has_n_input_shapes(&self, n: usize) -> bool {
        self.num_inputs() >= n && (0..n).all(|i| self.has_input_shape(i))
    }

    /// The node as the original names it in a message: `node Conv (conv1)`, `node Attention[<domain>]`.
    #[must_use]
    pub fn display_name(&self) -> String {
        let n = self.node;
        let domain = if n.domain.is_empty() { String::new() } else { format!("[{}]", n.domain) };
        let name = if n.name.is_empty() { String::new() } else { format!(" ({})", n.name) };
        format!("node {}{domain}{name}", n.op_type)
    }

    /// The shape of input `i`.
    ///
    /// # Errors
    ///
    /// The input has no type or no shape.
    pub fn input_shape(&self, i: usize) -> Result<&[Dim], InferenceFailure> {
        let t = self
            .input_type(i)
            .ok_or_else(|| fail_type(format!("Input {i} is null in {}.", self.display_name())))?;
        t.shape.as_deref().ok_or_else(|| {
            fail(format!("Input {i} must have a non null shape in {}.", self.display_name()))
        })
    }

    /// The shape of input `i`, when known.
    #[must_use]
    pub fn optional_input_shape(&self, i: usize) -> Option<&[Dim]> {
        self.input_type(i).and_then(|t| t.shape.as_deref())
    }

    /// The element type of input `i`.
    ///
    /// # Errors
    ///
    /// The input has no type, or its element type is unknown.
    pub fn input_elem(&self, i: usize) -> Result<DataType, InferenceFailure> {
        let t = self.input_type(i).ok_or_else(|| {
            fail_type(format!("Input {i} expected to have type but instead is null"))
        })?;
        t.elem.ok_or_else(|| fail_type(format!("Element type of input {i} unknown")))
    }

    /// Copies the element type of input `i` to output `o`.
    ///
    /// # Errors
    ///
    /// The input's type is unknown.
    pub fn propagate_elem(&mut self, i: usize, o: usize) -> Result<(), InferenceFailure> {
        let elem = self.input_elem(i)?;
        self.set_elem(o, elem)
    }

    /// Sets the element type of output `o`.
    ///
    /// # Errors
    ///
    /// Never; the signature keeps the functions uniform.
    pub fn set_elem(&mut self, o: usize, elem: DataType) -> Result<(), InferenceFailure> {
        if let Some(out) = self.outputs.get_mut(o) {
            out.elem = Some(elem);
        }
        Ok(())
    }

    /// Sets the element type of output `o` from a code of the format (an attribute `to` or `dtype`).
    ///
    /// # Errors
    ///
    /// A code of a type the executor does not take.
    pub fn set_elem_code(&mut self, o: usize, code: i64) -> Result<(), InferenceFailure> {
        let code =
            i32::try_from(code).map_err(|_| fail_type(format!("invalid data type {code}")))?;
        let elem = DataType::from_format_code(code).map_err(|e| fail_type(e.to_string()))?;
        self.set_elem(o, elem)
    }

    /// The element type of output `o` from an attribute naming a type, or `default` when the node leaves it out.
    ///
    /// # Errors
    ///
    /// The attribute is missing with no default, is not an integer, or names a type the executor does not take.
    pub fn elem_from_attribute(
        &mut self,
        name: &str,
        o: usize,
        default: Option<DataType>,
    ) -> Result<(), InferenceFailure> {
        let Some(a) = self.attribute(name) else {
            return match default {
                Some(d) => self.set_elem(o, d),
                None => Err(fail_type(format!(
                    "Value of attribute {name} not specified in {}.",
                    self.display_name()
                ))),
            };
        };
        let code = a.as_int().ok_or_else(|| {
            fail_type(format!(
                "Attribute {name} should be of integer type and specify a type in {}.",
                self.display_name()
            ))
        })?;
        self.set_elem_code(o, code)
    }

    /// Copies the shape of input `i` to output `o`, when known.
    pub fn propagate_shape(&mut self, i: usize, o: usize) {
        if let Some(shape) = self.optional_input_shape(i).map(<[Dim]>::to_vec)
            && let Some(out) = self.outputs.get_mut(o)
        {
            out.shape = Some(shape);
        }
    }

    /// Copies type and shape of the first input to the first output.
    ///
    /// # Errors
    ///
    /// The input's type is unknown.
    pub fn propagate_shape_and_type_from_first_input(&mut self) -> Result<(), InferenceFailure> {
        self.propagate_elem(0, 0)?;
        if self.has_n_input_shapes(1) {
            self.propagate_shape(0, 0);
        }
        Ok(())
    }

    /// Sets the shape of output `o`.
    pub fn set_shape(&mut self, o: usize, shape: Vec<Dim>) {
        if let Some(out) = self.outputs.get_mut(o) {
            out.shape = Some(shape);
        }
    }

    /// The rank of input `i` checked against `expected`.
    ///
    /// # Errors
    ///
    /// A known rank that differs.
    pub fn check_input_rank(&self, i: usize, expected: usize) -> Result<(), InferenceFailure> {
        match self.optional_input_shape(i) {
            Some(s) if s.len() != expected => Err(fail(format!(
                "Input {i} expected to have rank {expected} but has rank {} in {}.",
                s.len(),
                self.display_name()
            ))),
            _ => Ok(()),
        }
    }

    /// The shape an input of type shape gives (Reshape, Expand, ConstantOfShape): from its data, from the data
    /// propagated to it, or only its length when its own shape fixes it. `None` when nothing is known.
    ///
    /// # Errors
    ///
    /// Data that is not a list of integers.
    pub fn shape_input(&self, i: usize) -> Result<Option<Vec<ShapeValue>>, InferenceFailure> {
        if self.data.get(i).is_some_and(Option::is_some) {
            let ints = self.input_ints(i)?.unwrap_or_default();
            return Ok(Some(ints.into_iter().map(ShapeValue::Value).collect()));
        }
        if let Some(s) = self.symbolic_input(i) {
            return Ok(Some(s.dims.clone()));
        }
        match self.optional_input_shape(i) {
            Some([Dim::Value(n)]) => Ok(Some(vec![ShapeValue::Unknown; *n])),
            Some([_]) | None => Ok(None),
            Some(_) => Err(fail("shape input must be 1D tensor")),
        }
    }
}

/// Reads an axis attribute relative to a rank, as the format does.
///
/// # Errors
///
/// An axis outside `[-rank, rank)`.
pub fn normalize_axis(axis: i64, rank: usize, what: &str) -> Result<usize, InferenceFailure> {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    if axis < -r || axis >= r {
        return Err(fail(format!("{what} {axis} is out of bounds for tensor of rank {rank}")));
    }
    // In range, so not negative after the adjustment and under the rank.
    Ok(usize::try_from(if axis < 0 { axis + r } else { axis }).unwrap_or(0))
}
