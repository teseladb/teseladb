// Origin: fe89df5e8a0c52571c02fc1f50d37c0086965993f0f92658d997db62ca9a6e79
// Origin: 955d74b90d969bc454999db8e630f830517cb398947a3b465176d479cca02fe7
// Origin: a4cb49c2910de97cafffc08413c2b1a6e4a5e6189d34979d04f99ce653df5cfe
// Origin: be1fa41e7074f86fe98afa6cbd77de8fcc149d4dbf3e831eda8357efa28cee4d
//! The CPU a model is prepared for, and the adjustment of its weights to it (026 FR-081, FR-121).
//!
//! The crate reads no CPU: the server gives the math kernels the node chose when it started ([`CpuTarget`]), by the
//! names the math crate gives them, and whether the product of an unsigned byte by a signed one adds each pair of
//! products in 16 bits with saturation there (x86_64 SSE4.1, AVX2 and AVX-512 without VNNI).
//!
//! Where it does, the original turns the constant `i8` weights of the 8-bit products into `u8` before it prepares the
//! model, so that the products run unsigned by unsigned and no sum saturates. It does so only on x86_64, and here too,
//! whatever the target claims. The original does it only when a session option asks for it; the specification asks
//! for it on every such node. Per operator, the input of the weight and that of its zero point:
//!
//! | Operator | Domain | Versions | Weight | Zero point |
//! |----------|--------|----------|--------|------------|
//! | `QAttention` | contrib | 1 | 1 | 7 |
//! | `MatMulIntegerToFloat` | contrib | 1 | 1 | 5 |
//! | `DynamicQuantizeMatMul` | contrib | 1 | 1 | 3 |
//! | `QGemm` | contrib | 1 | 3 | 5 |
//! | `MatMulInteger` | standard | 10 | 1 | 3 |
//! | `QLinearMatMul` | standard | 10 | 3 | 5 |
//! | `QLinearConv` | standard | 10 | 3 | 5 |
//! | `DequantizeLinear` | contrib | 10, 13 | 0 | 2 |
//!
//! A weight converts when it is a constant of `i8` and its zero point, if the node has one, is too, and one of its
//! values is outside `[-64, 64]`, since a weight of seven bits cannot make a sum saturate; these are the original's
//! conditions. The specification adds one: the node, once its weight and zero point are `u8`, must have a kernel in the
//! registry. The original converts whatever the type of the activations and leaves a node of `i8` activations with no
//! kernel there; here such a node keeps its `i8` weight wherever no kernel reads `i8` activations with `u8` weights. Each byte gets its top bit flipped, which adds 128; the zero point too, or one of 128
//! when the node had none. Only a weight of the node's own graph converts, as in the original, which looks the weight up
//! in that graph. `DynamicQuantizeLSTM`, which the original converts with its two weights, is not in the set of
//! operators of the executor.

use std::collections::BTreeMap;

use crate::exec::registry::KernelRegistry;
use crate::model::{AttrValue, Graph, Initializer, Node, Value, ValueType, Weight};
use crate::onnx::normalize_domain;
use crate::schema::resolve;
use crate::tensor::{DataType, JobMemory, SymbolicShape, Tensor, TensorError, TensorShape};

/// An 8-bit product whose sums saturate: its operator, the versions of its schema, and the inputs of its weight and of
/// the weight's zero point.
struct S8OverflowOp {
    op: &'static str,
    domain: &'static str,
    versions: &'static [i64],
    weight: usize,
    zero_point: usize,
}

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The original's table of the operators whose weight turns into `u8`.
const S8_OVERFLOW_OPS: [S8OverflowOp; 8] = [
    S8OverflowOp { op: "QAttention", domain: CONTRIB, versions: &[1], weight: 1, zero_point: 7 },
    S8OverflowOp {
        op: "MatMulIntegerToFloat",
        domain: CONTRIB,
        versions: &[1],
        weight: 1,
        zero_point: 5,
    },
    S8OverflowOp {
        op: "DynamicQuantizeMatMul",
        domain: CONTRIB,
        versions: &[1],
        weight: 1,
        zero_point: 3,
    },
    S8OverflowOp { op: "QGemm", domain: CONTRIB, versions: &[1], weight: 3, zero_point: 5 },
    S8OverflowOp {
        op: "MatMulInteger",
        domain: STANDARD,
        versions: &[10],
        weight: 1,
        zero_point: 3,
    },
    S8OverflowOp {
        op: "QLinearMatMul",
        domain: STANDARD,
        versions: &[10],
        weight: 3,
        zero_point: 5,
    },
    S8OverflowOp { op: "QLinearConv", domain: STANDARD, versions: &[10], weight: 3, zero_point: 5 },
    S8OverflowOp {
        op: "DequantizeLinear",
        domain: CONTRIB,
        versions: &[10, 13],
        weight: 0,
        zero_point: 2,
    },
];

/// The largest magnitude of a weight value that no sum of two products saturates on.
const SEVEN_BITS: i8 = 64;
/// What flipping the top bit of a byte adds to it, and the zero point of a weight that had none.
const SIGN_FLIP: u8 = 0x80;
/// The suffix the original gives the name of a converted weight.
const U8_SUFFIX: &str = "_s8_2_u8";

/// The entry of [`S8_OVERFLOW_OPS`] of a node, if it has one.
fn overflow_op(node: &Node) -> Option<&'static S8OverflowOp> {
    let entry = S8_OVERFLOW_OPS.iter().find(|o| {
        o.op == node.op_type && normalize_domain(o.domain) == normalize_domain(&node.domain)
    })?;
    let since = resolve(node).ok()?.schema.since_version;
    entry.versions.contains(&since).then_some(entry)
}

/// Turns into `u8` the constant `i8` weights of the 8-bit products of `graph` and its subgraphs that saturate, with
/// their zero points, when `converts` (the CPU converts them, [`CpuTarget::converts_i8_weights`], or the bound of the
/// memory works out the model of such a CPU) and `registry` has a kernel for the converted node. The copies come back
/// in the order of their index in the table, which goes on after the `weights` of the file; the nodes read them in
/// place of the weights of the file.
///
/// # Errors
///
/// The index of a weight that cannot be copied and why.
pub(crate) fn turn_i8_weights_into_u8(
    graph: &mut Graph,
    weights: &[Weight<'_>],
    converts: bool,
    registry: &KernelRegistry,
    memory: &mut JobMemory,
) -> Result<Vec<Tensor<'static>>, (u32, TensorError)> {
    if !converts {
        return Ok(Vec::new());
    }
    let mut converter = Converter { weights, registry, added: Vec::new(), memory };
    converter.graph(graph)?;
    Ok(converter.added)
}

struct Converter<'a, 'w> {
    weights: &'a [Weight<'w>],
    registry: &'a KernelRegistry,
    added: Vec<Tensor<'static>>,
    memory: &'a mut JobMemory,
}

type ConvertResult<T> = Result<T, (u32, TensorError)>;

impl Converter<'_, '_> {
    /// The nodes of `graph` in order, the subgraphs of each before it, as the original recurses.
    fn graph(&mut self, graph: &mut Graph) -> ConvertResult<()> {
        // The weight of the file each converted one replaces, and the value of its copy in this graph.
        let mut copies = BTreeMap::new();
        for index in 0..graph.nodes.len() {
            for attr in &mut graph.nodes[index].attributes {
                match &mut attr.value {
                    AttrValue::Graph(sub) => self.graph(sub)?,
                    AttrValue::Graphs(subs) => {
                        for sub in subs {
                            self.graph(sub)?;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(op) = overflow_op(&graph.nodes[index]) {
                self.node(graph, index, op, &mut copies)?;
            }
        }
        Ok(())
    }

    /// The tensor of the file of the `i8` weight that `value` of `graph` is, if it is one.
    fn file_i8(&self, graph: &Graph, value: u32) -> Option<u32> {
        let init = graph.initializers.iter().find(|i| i.value == value)?;
        let weight = self.weights.get(init.tensor as usize)?;
        (weight.dtype == DataType::I8).then_some(init.tensor)
    }

    fn node(
        &mut self,
        graph: &mut Graph,
        index: usize,
        op: &S8OverflowOp,
        copies: &mut BTreeMap<u32, u32>,
    ) -> ConvertResult<()> {
        let node = &graph.nodes[index];
        let Some(weight_value) = node.inputs.get(op.weight).copied().flatten() else {
            return Ok(());
        };
        let Some(weight) = self.file_i8(graph, weight_value) else { return Ok(()) };
        let zero_point = match node.inputs.get(op.zero_point).copied().flatten() {
            None => None,
            Some(v) => match self.file_i8(graph, v) {
                Some(t) => Some((v, t)),
                None => return Ok(()),
            },
        };
        let saturates = self.weights[weight as usize]
            .data
            .iter()
            .any(|&b| !(-SEVEN_BITS..=SEVEN_BITS).contains(&i8::from_le_bytes([b])));
        // The converted node reads its weight and the weight's zero point in u8, the zero point added when it had none.
        let converted = [(op.weight, DataType::U8), (op.zero_point, DataType::U8)];
        if !saturates || self.registry.find_retyped(graph, node, &converted).is_err() {
            return Ok(());
        }
        let label = node.label().to_string();
        let new_weight = self.copy(graph, weight_value, weight, copies)?;
        let new_zero_point = match zero_point {
            Some((value, tensor)) => self.copy(graph, value, tensor, copies)?,
            None => self.zero_point_128(graph, &label)?,
        };
        let node = &mut graph.nodes[index];
        set_input(node, op.weight, new_weight);
        set_input(node, op.zero_point, new_zero_point);
        Ok(())
    }

    /// The value of the `u8` copy of weight `tensor` (value `value` of `graph`), made the first time.
    fn copy(
        &mut self,
        graph: &mut Graph,
        value: u32,
        tensor: u32,
        copies: &mut BTreeMap<u32, u32>,
    ) -> ConvertResult<u32> {
        if let Some(&copy) = copies.get(&tensor) {
            return Ok(copy);
        }
        let weight = &self.weights[tensor as usize];
        let bytes: Vec<u8> = weight.data.iter().map(|&b| b ^ SIGN_FLIP).collect();
        let shape = graph.value(value).and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.clone());
        let name = format!("{}{U8_SUFFIX}", weight.name);
        let dims = weight.dims.clone();
        let copy = self.add(graph, name, &dims, shape, bytes).map_err(|e| (tensor, e))?;
        copies.insert(tensor, copy);
        Ok(copy)
    }

    /// The value of a zero point of 128 for the weight of node `label`, which had none.
    fn zero_point_128(&mut self, graph: &mut Graph, label: &str) -> ConvertResult<u32> {
        let name = format!("{label}_weight_zp{U8_SUFFIX}");
        let shape = SymbolicShape::new(Vec::new()).ok();
        let index = self.next_index();
        self.add(graph, name, &[], shape, vec![SIGN_FLIP]).map_err(|e| (index, e))
    }

    fn next_index(&self) -> u32 {
        u32::try_from(self.weights.len() + self.added.len()).unwrap_or(u32::MAX)
    }

    /// Adds a weight of `u8` to the table and a value that reads it to `graph`.
    fn add(
        &mut self,
        graph: &mut Graph,
        name: String,
        dims: &[usize],
        shape: Option<SymbolicShape>,
        bytes: Vec<u8>,
    ) -> Result<u32, TensorError> {
        let tensor = Tensor::from_vec(TensorShape::new(dims)?, bytes, self.memory)?;
        let index = self.next_index();
        self.added.push(tensor);
        let value = u32::try_from(graph.values.len()).map_err(|_| TensorError::Overflow)?;
        graph.values.push(Value { name, ty: Some(ValueType { dtype: DataType::U8, shape }) });
        graph.initializers.push(Initializer { value, tensor: index });
        Ok(value)
    }
}

/// Input `index` of `node` reads `value`; missing optional inputs before it stay missing.
fn set_input(node: &mut Node, index: usize, value: u32) {
    if node.inputs.len() <= index {
        node.inputs.resize(index + 1, None);
    }
    node.inputs[index] = Some(value);
}

/// The math kernels of the CPU a model is prepared for, by the names the math crate gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CpuTarget {
    float_kernel: &'static str,
    quant_kernel: &'static str,
    u8s8_saturates: bool,
}

/// The name of the portable kernels in both families.
const PORTABLE: &str = "scalar";

impl CpuTarget {
    /// The CPU whose floating-point products run on `float_kernel` and 8-bit products on `quant_kernel`, and where the
    /// product of an unsigned byte by a signed one saturates in 16 bits (`u8s8_saturates`).
    #[must_use]
    pub fn new(
        float_kernel: &'static str,
        quant_kernel: &'static str,
        u8s8_saturates: bool,
    ) -> CpuTarget {
        CpuTarget { float_kernel, quant_kernel, u8s8_saturates }
    }

    /// The portable kernels, which every CPU has and which never saturate.
    #[must_use]
    pub fn portable() -> CpuTarget {
        CpuTarget::new(PORTABLE, PORTABLE, false)
    }

    /// The kernel of the floating-point products.
    #[must_use]
    pub fn float_kernel(&self) -> &'static str {
        self.float_kernel
    }

    /// The kernel of the 8-bit products.
    #[must_use]
    pub fn quant_kernel(&self) -> &'static str {
        self.quant_kernel
    }

    /// Whether the preparation turns the constant `i8` weights of the 8-bit products into `u8`: on x86_64, where the
    /// product of an unsigned byte by a signed one saturates.
    #[must_use]
    pub fn converts_i8_weights(&self) -> bool {
        cfg!(target_arch = "x86_64") && self.u8s8_saturates
    }
}
