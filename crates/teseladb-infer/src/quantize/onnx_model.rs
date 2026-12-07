// Origin: 1695618b252d7457efc5c6eb55d8ad959b1ef36039b364945d1e47f9a490e421
//! The model the quantizer edits (026 FR-127), from the original's `ONNXModel` of its quantization tool.
//!
//! As in the original, nodes read and write values by name and the weights are a list in order: a weight is added at
//! the end, unless one of its name is there already, and removed from its place. [`QModel::replace_gemm_with_matmul`]
//! turns a Gemm the quantizer can take into a MatMul and an Add, [`QModel::clean_initializers`] drops the weights
//! nothing reads, and [`topological_sort`] orders the nodes as the original does before it saves the model: nodes
//! without inputs first, then those the weights and inputs make ready, taken in the order of their names, then the rest
//! as they become ready.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::QuantizeError;
use super::subgraph::has_subgraphs;
use crate::model::{AttrValue, Attribute, Graph, Weight};
use crate::tensor::DataType;

/// A node, its values by name; an empty name is a missing optional value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QNode {
    pub(crate) name: String,
    pub(crate) domain: String,
    pub(crate) op_type: String,
    pub(crate) inputs: Vec<String>,
    pub(crate) outputs: Vec<String>,
    pub(crate) attributes: Vec<Attribute>,
}

impl QNode {
    /// A node of the standard domain, as the original's `make_node` with attributes sorted by name.
    pub(crate) fn make(
        op_type: &str,
        inputs: Vec<String>,
        outputs: Vec<String>,
        name: &str,
        attributes: Vec<Attribute>,
    ) -> QNode {
        let mut attributes = attributes;
        attributes.sort_by(|a, b| a.name.cmp(&b.name));
        QNode {
            name: name.to_string(),
            domain: String::new(),
            op_type: op_type.to_string(),
            inputs,
            outputs,
            attributes,
        }
    }

    /// The attribute of a name.
    pub(crate) fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

/// An integer attribute.
pub(crate) fn int_attribute(name: &str, value: i64) -> Attribute {
    Attribute { name: name.to_string(), value: AttrValue::Int(value) }
}

/// A weight: its name, type, dimensions and little-endian bytes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QInit<'a> {
    pub(crate) name: String,
    pub(crate) dtype: DataType,
    pub(crate) dims: Vec<usize>,
    pub(crate) data: Cow<'a, [u8]>,
}

/// The main graph being quantized.
#[derive(Clone, Debug, Default)]
pub(crate) struct QModel<'a> {
    pub(crate) nodes: Vec<QNode>,
    pub(crate) initializers: Vec<QInit<'a>>,
    pub(crate) inputs: Vec<String>,
    pub(crate) outputs: Vec<String>,
    /// The names the subgraphs of the nodes read from this graph.
    pub(crate) outer_reads: BTreeSet<String>,
    /// The tensors the subgraphs and the attributes refer to by index, with the weights the rewrite of a subgraph's
    /// Gemm transposes added at the end.
    pub(crate) table: Vec<Weight<'a>>,
    /// The names of the weights, in every graph, that were Constant nodes in the file.
    pub(crate) constants: BTreeSet<String>,
}

/// Whether a Gemm with these attributes becomes a MatMul (alpha and beta of 1, A not transposed), and then whether its
/// B is transposed.
pub(crate) fn gemm_as_matmul(attributes: &[Attribute]) -> Option<bool> {
    let find = |n: &str| attributes.iter().find(|a| a.name == n);
    let float = |n: &str| find(n).and_then(Attribute::as_float).unwrap_or(1.0);
    let int = |n: &str| find(n).and_then(Attribute::as_int).unwrap_or(0);
    (float("alpha") == 1.0 && float("beta") == 1.0 && int("transA") == 0)
        .then(|| int("transB") == 1)
}

impl<'a> QModel<'a> {
    pub(crate) fn get_initializer(&self, name: &str) -> Option<&QInit<'a>> {
        self.initializers.iter().find(|t| t.name == name)
    }

    /// Adds a weight unless one of its name is there.
    pub(crate) fn add_initializer(&mut self, tensor: QInit<'a>) {
        if self.get_initializer(&tensor.name).is_none() {
            self.initializers.push(tensor);
        }
    }

    /// Adds weights at the end, as they are.
    pub(crate) fn initializer_extend(&mut self, tensors: Vec<QInit<'a>>) {
        self.initializers.extend(tensors);
    }

    /// Removes the weight of a name, which its callers know is there (the names of the weights are unique), and the
    /// graph input of that name.
    pub(crate) fn remove_initializer(&mut self, name: &str) {
        self.initializers.retain(|t| t.name != name);
        self.inputs.retain(|n| n != name);
    }

    /// The graph inputs that are not weights.
    pub(crate) fn non_initializer_inputs(&self) -> BTreeSet<String> {
        let weights: BTreeSet<&str> = self.initializers.iter().map(|t| t.name.as_str()).collect();
        self.inputs.iter().filter(|n| !weights.contains(n.as_str())).cloned().collect()
    }

    /// Replaces each Gemm with alpha and beta of 1 and A not transposed by a MatMul, and an Add of C when it has one.
    /// A transposed B that is a weight is transposed in place; another gets a Transpose. Returns the new values with
    /// the value whose type each takes: the MatMul output that of the Gemm output, the transposed B that of B.
    /// The subgraphs of the nodes go first, as [`super::subgraph`] says; `version` is the opset of the standard domain.
    pub(crate) fn replace_gemm_with_matmul(&mut self, version: i64) -> Vec<(String, String)> {
        let mut typed_as = Vec::new();
        let mut new_nodes = Vec::with_capacity(self.nodes.len());
        for node in std::mem::take(&mut self.nodes) {
            let node = if has_subgraphs(&node.attributes) {
                self.rewrite_subgraphs(node, version)
            } else {
                node
            };
            let gemm = if node.op_type == "Gemm" { gemm_as_matmul(&node.attributes) } else { None };
            let Some(trans_b) = gemm else {
                new_nodes.push(node);
                continue;
            };
            let mut input_b = node.inputs[1].clone();
            if trans_b {
                if self.get_initializer(&input_b).is_some() {
                    self.transpose_initializer(&input_b);
                } else {
                    let transposed = format!("{input_b}_Transposed");
                    let name = if node.name.is_empty() {
                        String::new()
                    } else {
                        format!("{}_Transpose", node.name)
                    };
                    new_nodes.push(QNode::make(
                        "Transpose",
                        vec![input_b.clone()],
                        vec![transposed.clone()],
                        &name,
                        Vec::new(),
                    ));
                    typed_as.push((transposed.clone(), input_b.clone()));
                    input_b = transposed;
                }
            }
            let has_c = node.inputs.len() > 2;
            let matmul_out =
                if has_c { format!("{}_MatMul", node.outputs[0]) } else { node.outputs[0].clone() };
            let suffixed = |s: &str| {
                if node.name.is_empty() { String::new() } else { format!("{}{s}", node.name) }
            };
            new_nodes.push(QNode::make(
                "MatMul",
                vec![node.inputs[0].clone(), input_b],
                vec![matmul_out.clone()],
                &suffixed("_MatMul"),
                Vec::new(),
            ));
            if has_c {
                typed_as.push((matmul_out.clone(), node.outputs[0].clone()));
                new_nodes.push(QNode::make(
                    "Add",
                    vec![matmul_out, node.inputs[2].clone()],
                    node.outputs.clone(),
                    &suffixed("_Add"),
                    Vec::new(),
                ));
            }
        }
        self.nodes = new_nodes;
        typed_as
    }

    /// Transposes the weight of a name, which its callers know is there, in place when it has two dimensions; as the
    /// original, removes it and adds it at the end, and drops its graph input.
    pub(crate) fn transpose_initializer(&mut self, name: &str) {
        let (moved, kept): (Vec<QInit<'a>>, Vec<QInit<'a>>) =
            std::mem::take(&mut self.initializers).into_iter().partition(|t| t.name == name);
        self.initializers = kept;
        self.inputs.retain(|n| n != name);
        self.initializers.extend(moved.into_iter().map(|b| {
            match transposed(b.dtype.size(), &b.dims, &b.data) {
                Some((dims, data)) => QInit { dims, data: Cow::Owned(data), ..b },
                None => b,
            }
        }));
    }

    /// Drops the weights nothing reads, and their graph inputs, as the original's `clean_initializers`.
    ///
    /// # Errors
    ///
    /// [`QuantizeError::UnknownTensors`] for the names read that no node, weight or input gives.
    pub(crate) fn clean_initializers(&mut self) -> Result<(), QuantizeError> {
        let mut requesting: BTreeSet<String> = self
            .nodes
            .iter()
            .flat_map(|n| n.inputs.iter())
            .filter(|n| !n.is_empty())
            .cloned()
            .collect();
        requesting.extend(self.outputs.iter().filter(|n| !n.is_empty()).cloned());
        requesting.extend(self.outer_reads.iter().cloned());
        for node in &self.nodes {
            for out in &node.outputs {
                requesting.remove(out);
            }
        }
        let mut unused = Vec::new();
        for t in &self.initializers {
            if !requesting.remove(&t.name) {
                unused.push(t.name.clone());
            }
        }
        for name in unused {
            self.remove_initializer(&name);
        }
        for input in &self.inputs {
            requesting.remove(input);
        }
        if requesting.is_empty() {
            Ok(())
        } else {
            Err(QuantizeError::UnknownTensors { names: requesting.into_iter().collect() })
        }
    }
}

/// The dimensions and bytes of a 2-D tensor transposed, its elements of `size` bytes; `None` for another rank.
pub(crate) fn transposed(
    size: usize,
    dims: &[usize],
    data: &[u8],
) -> Option<(Vec<usize>, Vec<u8>)> {
    let &[rows, cols] = dims else {
        return None;
    };
    let mut out = vec![0u8; data.len()];
    for r in 0..rows {
        for c in 0..cols {
            let from = (r * cols + c) * size;
            let to = (c * rows + r) * size;
            out[to..to + size].copy_from_slice(&data[from..from + size]);
        }
    }
    Some((vec![cols, rows], out))
}

/// The nodes in the original's topological order (`ONNXModel.topological_sort`).
///
/// # Errors
///
/// [`QuantizeError::NotADag`] when some node never gets ready.
pub(crate) fn topological_sort(
    nodes: &[QNode],
    initializers: &[String],
    inputs: &[String],
) -> Result<Vec<QNode>, QuantizeError> {
    let mut deps_count = vec![0usize; nodes.len()];
    let mut deps_to_nodes: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut sorted: Vec<usize> = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        deps_count[i] = node.inputs.iter().filter(|n| !n.is_empty()).count();
        if deps_count[i] == 0 {
            sorted.push(i);
            continue;
        }
        for name in node.inputs.iter().filter(|n| !n.is_empty()) {
            deps_to_nodes.entry(name.as_str()).or_default().push(i);
        }
    }
    let mut ready_names: Vec<&str> =
        initializers.iter().chain(inputs).map(String::as_str).collect();
    ready_names.sort_unstable();
    ready_names.dedup();
    let release = |name: &str, deps_count: &mut Vec<usize>, sorted: &mut Vec<usize>| {
        if let Some(waiting) = deps_to_nodes.get(name) {
            for &i in waiting {
                deps_count[i] -= 1;
                if deps_count[i] == 0 {
                    sorted.push(i);
                }
            }
        }
    };
    for name in ready_names {
        release(name, &mut deps_count, &mut sorted);
    }
    let mut start = 0;
    while start < sorted.len() {
        let outputs = nodes[sorted[start]].outputs.clone();
        for out in &outputs {
            release(out, &mut deps_count, &mut sorted);
        }
        start += 1;
    }
    if sorted.len() != nodes.len() {
        return Err(QuantizeError::NotADag);
    }
    Ok(sorted.into_iter().map(|i| nodes[i].clone()).collect())
}

/// The names the nodes of `g` and of its subgraphs read and `g` does not write.
pub(crate) fn outer_reads(g: &Graph) -> BTreeSet<String> {
    let name = |id: u32| g.values.get(id as usize).map_or(String::new(), |v| v.name.clone());
    let mut defined: BTreeSet<String> = g.inputs.iter().map(|&v| name(v)).collect();
    defined.extend(g.initializers.iter().map(|i| name(i.value)));
    let mut reads: BTreeSet<String> = g.outputs.iter().map(|&v| name(v)).collect();
    for node in &g.nodes {
        defined.extend(node.outputs.iter().flatten().map(|&v| name(v)));
        reads.extend(node.inputs.iter().flatten().map(|&v| name(v)));
        for sub in node.subgraphs() {
            reads.extend(outer_reads(sub));
        }
    }
    reads.retain(|n| !defined.contains(n));
    // A value index outside the graph has the empty name, which names nothing.
    reads.remove("");
    reads
}
