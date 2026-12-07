// Origin: 1695618b252d7457efc5c6eb55d8ad959b1ef36039b364945d1e47f9a490e421
//! The Gemm nodes inside subgraphs (026 FR-127), from the original's `ONNXModel.__replace_gemm_with_matmul`, which walks
//! the subgraphs of every node before it looks at the node itself, even though the quantizer leaves the subgraphs in
//! floats without its `EnableSubgraph` option.
//!
//! A Gemm the quantizer can take becomes a MatMul and an Add there too. Its transposed B is looked for among the
//! weights of its graph and of the graphs around it, the innermost first, and is transposed in place in the graph that
//! has it and moved to the end of that graph's weights; a B that is no weight gets a Transpose. A weight that was a
//! Constant node in the file is no weight to the original, which keeps such nodes as nodes. A node with subgraphs is
//! made again as the original's `make_node` makes it: in the standard domain, with its attributes sorted by name.

use std::borrow::Cow;
use std::collections::BTreeSet;

use super::onnx_model::{QModel, QNode, gemm_as_matmul, transposed};
use crate::model::{AttrValue, Attribute, Graph, Initializer, Node, Value, ValueType, Weight};
use crate::tensor::{Dim, SymbolicShape};

const GEMM: &str = "Gemm";
const MATMUL: &str = "MatMul";
const ADD: &str = "Add";
const TRANSPOSE: &str = "Transpose";

/// Transpositions of weights of the graphs around the one rewritten, each with the depth of its graph.
type Pending = Vec<(usize, String)>;

/// The graph that holds the B of a Gemm as a weight.
enum Owner {
    /// The graph being rewritten.
    Here,
    /// A graph around it, by its depth.
    Outer(usize),
    /// The main graph.
    Main,
}

/// Whether some attribute holds a subgraph.
pub(crate) fn has_subgraphs(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|a| matches!(a.value, AttrValue::Graph(_) | AttrValue::Graphs(_)))
}

fn subgraphs_mut(value: &mut AttrValue) -> &mut [Graph] {
    match value {
        AttrValue::Graph(g) => std::slice::from_mut(g),
        AttrValue::Graphs(gs) => gs.as_mut_slice(),
        _ => &mut [],
    }
}

/// The index of the value of a name, added to the graph without a type when it has none.
fn value_of(g: &mut Graph, name: &str) -> u32 {
    if let Some(id) = g.value_id(name) {
        return id;
    }
    g.values.push(Value { name: name.to_string(), ty: None });
    u32::try_from(g.values.len() - 1).unwrap_or(u32::MAX)
}

fn name_of(g: &Graph, id: Option<u32>) -> String {
    id.and_then(|v| g.value(v)).map_or_else(String::new, |v| v.name.clone())
}

/// `name` followed by `suffix`, or empty for a node without a name, as the original names the nodes it adds.
fn suffixed(name: &str, suffix: &str) -> String {
    if name.is_empty() { String::new() } else { format!("{name}{suffix}") }
}

fn standard_node(
    op_type: &str,
    name: String,
    inputs: Vec<Option<u32>>,
    outputs: Vec<Option<u32>>,
    version: i64,
) -> Node {
    Node {
        name,
        domain: String::new(),
        op_type: op_type.to_string(),
        overload: String::new(),
        version,
        inputs,
        outputs,
        attributes: Vec::new(),
    }
}

impl QModel<'_> {
    /// A node of the main graph with the Gemm nodes of its subgraphs rewritten, made again as the original's
    /// `make_node` makes it.
    pub(crate) fn rewrite_subgraphs(&mut self, node: QNode, version: i64) -> QNode {
        let mut node = node;
        let mut outer = Vec::new();
        for a in &mut node.attributes {
            for sub in subgraphs_mut(&mut a.value) {
                // Nothing is pending at the first depth: the graphs around it are the main one.
                let _ = self.rewrite_graph(sub, &mut outer, version);
            }
        }
        node.attributes.sort_by(|a, b| a.name.cmp(&b.name));
        node.domain.clear();
        node
    }

    /// The names of the weights of `g` the original sees: those that were not Constant nodes.
    fn weight_names(&self, g: &Graph) -> BTreeSet<String> {
        g.initializers
            .iter()
            .map(|i| name_of(g, Some(i.value)))
            .filter(|n| !self.constants.contains(n))
            .collect()
    }

    fn owner(&self, g: &Graph, outer: &[BTreeSet<String>], name: &str) -> Option<Owner> {
        if self.weight_names(g).contains(name) {
            return Some(Owner::Here);
        }
        if let Some(depth) = outer.iter().rposition(|names| names.contains(name)) {
            return Some(Owner::Outer(depth));
        }
        self.get_initializer(name).map(|_| Owner::Main)
    }

    /// Rewrites the Gemm nodes of `g` and of its subgraphs, `outer` holding the weights of the graphs around it; returns
    /// the transpositions left for those graphs.
    fn rewrite_graph(
        &mut self,
        g: &mut Graph,
        outer: &mut Vec<BTreeSet<String>>,
        version: i64,
    ) -> Pending {
        let depth = outer.len();
        let mut pending = Pending::new();
        let mut nodes = Vec::with_capacity(g.nodes.len());
        for node in std::mem::take(&mut g.nodes) {
            let mut node = node;
            if has_subgraphs(&node.attributes) {
                outer.push(self.weight_names(g));
                for a in &mut node.attributes {
                    for sub in subgraphs_mut(&mut a.value) {
                        for (at, name) in self.rewrite_graph(sub, outer, version) {
                            if at == depth {
                                self.transpose_local(g, &name);
                            } else {
                                pending.push((at, name));
                            }
                        }
                    }
                }
                outer.pop();
                node.attributes.sort_by(|a, b| a.name.cmp(&b.name));
                node.domain.clear();
                node.version = version;
            }
            match (node.op_type == GEMM).then(|| gemm_as_matmul(&node.attributes)).flatten() {
                Some(trans_b) => {
                    self.gemm_to_matmul(g, outer, node, trans_b, version, &mut nodes, &mut pending);
                }
                None => nodes.push(node),
            }
        }
        g.nodes = nodes;
        pending
    }

    /// The MatMul, and the Add of C when there is one, that replace a Gemm of `g`.
    #[allow(clippy::too_many_arguments)]
    fn gemm_to_matmul(
        &mut self,
        g: &mut Graph,
        outer: &[BTreeSet<String>],
        node: Node,
        trans_b: bool,
        version: i64,
        nodes: &mut Vec<Node>,
        pending: &mut Pending,
    ) {
        let input_b = node.inputs.get(1).copied().flatten();
        let mut b = input_b;
        if trans_b {
            let b_name = name_of(g, input_b);
            match self.owner(g, outer, &b_name) {
                Some(Owner::Here) => self.transpose_local(g, &b_name),
                Some(Owner::Outer(at)) => pending.push((at, b_name)),
                Some(Owner::Main) => self.transpose_initializer(&b_name),
                None => {
                    let t = value_of(g, &format!("{b_name}_Transposed"));
                    let name = suffixed(&node.name, "_Transpose");
                    nodes.push(standard_node(
                        TRANSPOSE,
                        name,
                        vec![input_b],
                        vec![Some(t)],
                        version,
                    ));
                    b = Some(t);
                }
            }
        }
        let has_c = node.inputs.len() > 2;
        let output = node.outputs.first().copied().flatten();
        let matmul_out = if has_c {
            Some(value_of(g, &format!("{}_MatMul", name_of(g, output))))
        } else {
            output
        };
        let a = node.inputs.first().copied().flatten();
        let matmul = suffixed(&node.name, "_MatMul");
        nodes.push(standard_node(MATMUL, matmul, vec![a, b], vec![matmul_out], version));
        if has_c {
            let add = suffixed(&node.name, "_Add");
            nodes.push(standard_node(
                ADD,
                add,
                vec![matmul_out, node.inputs[2]],
                node.outputs,
                version,
            ));
        }
    }

    /// Transposes a weight of `g` in place and moves it to the end of the weights the original sees, ahead of those
    /// that were Constant nodes; the graph input of its name goes away.
    /// The callers know the weight is there: [`Self::owner`] found it in `g`, or in the weights of `g` it kept. A
    /// weight whose tensor is outside the table goes away, as nothing can transpose it.
    fn transpose_local(&mut self, g: &mut Graph, name: &str) {
        let (moved, kept): (Vec<Initializer>, Vec<Initializer>) =
            std::mem::take(&mut g.initializers)
                .into_iter()
                .partition(|i| name_of(g, Some(i.value)) == name);
        g.initializers = kept;
        for init in moved {
            let Some(w) = self.table.get(init.tensor as usize) else {
                continue;
            };
            let (dims, data) = transposed(w.dtype.size(), &w.dims, &w.data)
                .unwrap_or((w.dims.clone(), w.data.to_vec()));
            let dtype = w.dtype;
            let tensor = u32::try_from(self.table.len()).unwrap_or(u32::MAX);
            let shape = SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).ok();
            self.table.push(Weight { name: name.to_string(), dtype, dims, data: Cow::Owned(data) });
            for v in g.values.iter_mut().filter(|v| v.name == name) {
                v.ty = Some(ValueType { dtype, shape: shape.clone() });
            }
            let end = g
                .initializers
                .iter()
                .position(|i| self.constants.contains(&name_of(g, Some(i.value))))
                .unwrap_or(g.initializers.len());
            g.initializers.insert(end, Initializer { value: init.value, tensor });
            g.inputs.retain(|&v| v != init.value);
        }
    }
}
