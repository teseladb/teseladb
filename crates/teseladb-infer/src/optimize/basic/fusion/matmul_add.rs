// Origin: ef1858c10527ddc5ef32108bcb60cd47f6b40cacfad368514122bef1d335ab55
// Origin: ae1e8f48c8a2e161e6644851073a6804ba3a09e47249fc262feb3245ff49b884
//! The fusion of a MatMul and the Add after it into a Gemm (026 FR-126), from the original's `MatMulAddFusion`. The
//! Add's other input becomes the Gemm's bias when it broadcasts one way over the product: `(N)`, `(1, N)`, `(M, 1)` or
//! `(M, N)`. A first input of other than two dimensions, of a known shape, is reshaped to a matrix before the Gemm
//! and the product back after it. The MatMul and Add pairs of an attention pattern are kept for its own fusion unless
//! told otherwise.

use std::collections::BTreeSet;

use super::STANDARD;
use crate::model::{Node, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim, SymbolicShape};

const MATMUL_VERSIONS: [i64; 3] = [1, 9, 13];
const ADD_VERSIONS: [i64; 3] = [7, 13, 14];
/// The rank of the inputs of a Gemm.
const GEMM_RANK: usize = 2;
/// The MatMul readers of the normalization that starts an attention pattern.
const ATTENTION_MATMULS: usize = 3;
/// The readers of that normalization that are not Shape nodes: its three MatMul and one Add.
const ATTENTION_NON_SHAPE_READERS: usize = 4;

/// Fuses a MatMul and the Add after it into a Gemm.
#[derive(Clone, Copy, Debug)]
pub struct MatMulAddFusion {
    /// Whether the pairs of an attention pattern are kept for the attention fusion.
    pub preserve_attention_pattern: bool,
}

impl Default for MatMulAddFusion {
    fn default() -> Self {
        MatMulAddFusion { preserve_attention_pattern: true }
    }
}

/// The normalizations and Add nodes of the attention patterns met, as the original's `AttentionPatternCache`: an
/// attention pattern has four MatMul and Add pairs, three after a LayerNormalization and one whose output is added to
/// it.
#[derive(Default)]
struct AttentionPatternCache {
    ln_nodes: BTreeSet<usize>,
    add_nodes: BTreeSet<usize>,
}

impl AttentionPatternCache {
    fn is_attention_pattern(&mut self, graph: &Editor, matmul: usize, add: usize) -> bool {
        let parent = graph
            .node(matmul)
            .and_then(|n| n.inputs.first().copied().flatten())
            .and_then(|v| graph.producer(v))
            .map(|(p, _)| p);
        if parent.is_some_and(|p| self.ln_nodes.contains(&p)) || self.add_nodes.contains(&add) {
            return true;
        }
        let Some(parent) = parent else { return false };
        let Some(ln) = graph.node(parent).filter(|n| n.op_type == "LayerNormalization") else {
            return false;
        };
        let edges = graph.output_edges(parent);
        let mut ln_add = None;
        let (mut adds, mut matmuls, mut shapes) = (0, 0, 0);
        for e in &edges {
            match graph.node(e.dst).map(|n| n.op_type.as_str()) {
                Some("Add") => {
                    ln_add = Some(e.dst);
                    adds += 1;
                }
                Some("MatMul") => matmuls += 1,
                Some("Shape") => shapes += 1,
                _ => {}
            }
        }
        if adds != 1
            || matmuls != ATTENTION_MATMULS
            || edges.len().checked_sub(ATTENTION_NON_SHAPE_READERS) != Some(shapes)
        {
            return false;
        }
        let Some(ln_add) = ln_add.and_then(|a| graph.node(a)) else { return false };
        let ln_out = ln.outputs.first().copied().flatten();
        let index = if ln_add.inputs.first().copied().flatten() == ln_out { 1 } else { 0 };
        let attn_add = ln_add
            .inputs
            .get(index)
            .copied()
            .flatten()
            .and_then(|v| graph.producer(v))
            .map(|(p, _)| p)
            .filter(|&p| graph.node(p).is_some_and(|n| n.op_type == "Add"));
        let Some(attn_add) = attn_add else { return false };
        self.ln_nodes.insert(parent);
        self.add_nodes.insert(attn_add);
        true
    }
}

fn value_type(graph: &Editor, value: Option<u32>) -> Option<&ValueType> {
    graph.value(value?)?.ty.as_ref()
}

fn dims(graph: &Editor, value: Option<u32>) -> Option<Vec<Dim>> {
    Some(value_type(graph, value)?.shape.as_ref()?.dims().to_vec())
}

fn known(dim: &Dim) -> Option<usize> {
    match dim {
        Dim::Value(v) => Some(*v),
        _ => None,
    }
}

/// The values of a shape, when all are known.
fn known_dims(dims: &[Dim]) -> Option<Vec<usize>> {
    dims.iter().map(known).collect()
}

/// What a fusion needs: the MatMul and Add, which input of the Add is the bias, and the sizes of the reshapes when
/// the first input is not a matrix.
struct Fusion {
    matmul: usize,
    add: usize,
    bias_index: usize,
    reshape: Option<Reshape>,
}

/// The shape of the first input and the sizes M, K and N of the product.
struct Reshape {
    a_dims: Vec<usize>,
    m: usize,
    k: usize,
    n: usize,
}

impl MatMulAddFusion {
    /// The fusion of the MatMul `node`, when it fuses.
    fn fusion(
        &self,
        graph: &Editor,
        node: usize,
        cache: &mut AttentionPatternCache,
    ) -> Option<Fusion> {
        let matmul = graph.node(node)?;
        let edges = graph.output_edges(node);
        if !is_supported_optype_version_and_domain(matmul, "MatMul", &MATMUL_VERSIONS, STANDARD)
            || edges.len() != 1
            || graph.node_produces_graph_output(node)
        {
            return None;
        }
        let add_index = edges[0].dst;
        let add = graph.node(add_index)?;
        if !is_supported_optype_version_and_domain(add, "Add", &ADD_VERSIONS, STANDARD) {
            return None;
        }
        let a = matmul.inputs.first().copied().flatten();
        let matmul_type = value_type(graph, a)?;
        let add_type = value_type(graph, add.inputs.first().copied().flatten())?;
        // A Gemm reads floating point of one type.
        if matmul_type.dtype != add_type.dtype || matmul_type.dtype != DataType::F32 {
            return None;
        }
        let a_shape = dims(graph, a)?;
        let b_shape = dims(graph, matmul.inputs.get(1).copied().flatten())?;
        if b_shape.len() != GEMM_RANK {
            return None;
        }
        let need_reshape = a_shape.len() != GEMM_RANK;
        let dim_n = &b_shape[1];
        let mut reshape = None;
        if need_reshape {
            if self.preserve_attention_pattern && cache.is_attention_pattern(graph, node, add_index)
            {
                return None;
            }
            let a_dims = known_dims(&a_shape)?;
            let (k, n) = (known(&b_shape[0])?, known(dim_n)?);
            let m = a_dims[..a_dims.len().saturating_sub(1)].iter().product();
            reshape = Some(Reshape { a_dims, m, k, n });
        }
        let matmul_out = matmul.outputs.first().copied().flatten();
        let bias_index = usize::from(add.inputs.first().copied().flatten() == matmul_out);
        let bias_shape = dims(graph, add.inputs.get(bias_index).copied().flatten())?;
        let one = |d: &Dim| *d == Dim::Value(1);
        let valid = match bias_shape.as_slice() {
            [d] => d == dim_n,
            [d0, d1] if !need_reshape => {
                (one(d0) && d1 == dim_n) || (*d0 == a_shape[0] && (one(d1) || d1 == dim_n))
            }
            _ => false,
        };
        valid.then_some(Fusion { matmul: node, add: add_index, bias_index, reshape })
    }

    fn apply_fusion(graph: &mut Editor, weights: &mut Vec<Weight<'_>>, fusion: &Fusion) {
        let (Some(matmul), Some(add)) =
            (graph.node(fusion.matmul).cloned(), graph.node(fusion.add).cloned())
        else {
            return;
        };
        let mut gemm_inputs = matmul.inputs.clone();
        gemm_inputs.push(add.inputs.get(fusion.bias_index).copied().flatten());
        let mut gemm_outputs = add.outputs.clone();
        if let Some(r) = &fusion.reshape {
            let a = gemm_inputs.first().copied().flatten();
            let dtype = value_type(graph, a).map_or(DataType::F32, |t| t.dtype);
            let reshape = ReshapeNode { matmul: &matmul, dtype, m: r.m };
            let input = reshape.add(graph, weights, true, a, &[r.m, r.k], r.k);
            gemm_inputs[0] = Some(input);
            let mut out_dims = r.a_dims.clone();
            if let Some(last) = out_dims.last_mut() {
                *last = r.n;
            }
            let out = gemm_outputs.first().copied().flatten();
            let output = reshape.add(graph, weights, false, out, &out_dims, r.n);
            gemm_outputs = vec![Some(output)];
        }
        let gemm = Node {
            name: graph.generate_node_name(&format!("{}/MatMulAddFusion", matmul.name)),
            op_type: "Gemm".to_string(),
            inputs: gemm_inputs,
            outputs: gemm_outputs,
            attributes: Vec::new(),
            ..matmul
        };
        graph.add_node(gemm);
        graph.remove_node(fusion.matmul);
        graph.remove_node(fusion.add);
    }
}

/// The Reshapes around the Gemm when the first input is not a matrix, of the MatMul's domain and version.
struct ReshapeNode<'n> {
    matmul: &'n Node,
    dtype: DataType,
    m: usize,
}

impl ReshapeNode<'_> {
    /// Adds a Reshape to `shape`, as the original's `add_reshape`: the input one reshapes `value` into a new value of
    /// `[M, columns]`, the output one reshapes a new value of `[M, columns]` into `value`; the new value.
    fn add(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        is_input: bool,
        value: Option<u32>,
        shape: &[usize],
        columns: usize,
    ) -> u32 {
        let name = if is_input { "gemm_input" } else { "gemm_output" };
        let shape_name = graph.generate_node_name(&format!("{name}_shape"));
        let bytes = shape.iter().flat_map(|&d| (d as i64).to_le_bytes()).collect();
        let shape_value =
            graph.add_initializer(weights, &shape_name, DataType::I64, vec![shape.len()], bytes);
        let ty = ValueType { dtype: self.dtype, shape: shape_of(&[self.m, columns]) };
        let new_value = graph.add_value(&format!("{name}_reshape_arg"), Some(ty));
        let (input, output) =
            if is_input { (value, Some(new_value)) } else { (Some(new_value), value) };
        let reshape = Node {
            name: graph.generate_node_name(&format!("{name}_reshape")),
            op_type: "Reshape".to_string(),
            inputs: vec![input, Some(shape_value)],
            outputs: vec![output],
            attributes: Vec::new(),
            ..self.matmul.clone()
        };
        graph.add_node(reshape);
        new_value
    }
}

fn shape_of(dims: &[usize]) -> Option<SymbolicShape> {
    SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).ok()
}

impl GraphTransformer for MatMulAddFusion {
    fn name(&self) -> &str {
        "MatMulAddFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        let mut cache = AttentionPatternCache::default();
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            if let Some(fusion) = self.fusion(graph, index, &mut cache) {
                Self::apply_fusion(graph, weights, &fusion);
                modified = true;
            }
        }
        Ok(modified)
    }
}
