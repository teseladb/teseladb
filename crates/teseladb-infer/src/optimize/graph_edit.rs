// Origin: b47728faa27ad057847734c73689fba1925174d80f575cb05fb45ace88212b6b
// Origin: 33c665b2dc7a1692068764720ed6a604e39696ce90de89532f4e00d27769b9e7
// Origin: 75cf34a4ecae6d4f729d32d3ba1a20e19c053eb863e7b170d83380acbbc5e1f6
// Origin: ae2a0dd04dcde5a50d4921c7c8b6a0ffbf39805af9409c3edb8ea90cedfcb0d2
//! The editing of a graph by the optimizers (026 FR-126), from the original's graph helpers and its optimizer
//! helpers.
//!
//! [`Editor`] holds a graph while it is edited: its nodes keep their index when others are removed or added, as the
//! original's node indices do. The edges of the original are the values here: a node writes a value and the nodes
//! that read it are its consumers, either as an input or as a value of the graph that one of their subgraphs reads by
//! name (an implicit input). An edge leaves a node that writes a value; a value that is a graph input or a weight has
//! no edge, as in the original. [`Editor::into_graph`] gives the graph back in topological order, without the values
//! and weights nothing reads, as the original's resolution of the graph does after a transformer changes it.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::OptimizeError;
use crate::model::{Graph, Initializer, Node, Value, ValueType, Weight};
use crate::onnx::normalize_domain;
use crate::schema::resolve;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// An edge: value `value`, output `src_output` of node `src`, read by node `dst` at `dst_input`. An index past the
/// explicit inputs of `dst` is one of its implicit inputs, in the order of [`Editor::implicit_inputs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    /// The node that writes the value.
    pub src: usize,
    /// Its output.
    pub src_output: usize,
    /// The node that reads it.
    pub dst: usize,
    /// Its input.
    pub dst_input: usize,
    /// The value.
    pub value: u32,
}

/// One step of a path of edges that [`Editor::find_path`] looks for.
#[derive(Clone, Copy, Debug)]
pub struct EdgeEndToMatch {
    /// The output of the node that writes the value.
    pub src_arg_index: usize,
    /// The input of the node that reads it.
    pub dst_arg_index: usize,
    /// The operator of the node at the other end.
    pub op_type: &'static str,
    /// The versions of its schema.
    pub versions: &'static [i64],
    /// Its domain.
    pub domain: &'static str,
}

/// A node [`Editor::removable_node`] found removable, with the way its readers get their value back; only the editor
/// makes one, so [`Editor::remove_node_and_merge`] cannot fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovableNode {
    index: usize,
    merge: Merge,
}

/// Where the readers of a removed node read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Merge {
    /// The output of the node that writes its one input.
    Edge { src: usize, src_output: usize },
    /// Its single input, which no node writes.
    Value(u32),
}

/// A graph being edited.
#[derive(Clone, Debug, Default)]
pub struct Editor {
    /// Name.
    pub name: String,
    /// Values, by index.
    pub values: Vec<Value>,
    /// Inputs.
    pub inputs: Vec<u32>,
    /// Outputs.
    pub outputs: Vec<u32>,
    /// Weights.
    pub initializers: Vec<Initializer>,
    nodes: Vec<Option<Node>>,
    outer_constants: BTreeMap<String, u32>,
}

/// The names the nodes of `g` and of its subgraphs read and `g` does not write, in the order they are first read.
fn outer_reads(g: &Graph) -> Vec<String> {
    let mut defined: BTreeSet<&str> = BTreeSet::new();
    // A value id the graph does not hold has no name, and is neither written nor read.
    let name = |&id: &u32| g.value(id).map(|v| v.name.as_str());
    defined.extend(g.inputs.iter().filter_map(name));
    defined.extend(g.initializers.iter().filter_map(|i| name(&i.value)));
    for node in &g.nodes {
        defined.extend(node.outputs.iter().flatten().filter_map(name));
    }
    let mut reads: Vec<String> = Vec::new();
    let mut push = |n: &str| {
        if !defined.contains(n) && !reads.iter().any(|r| r == n) {
            reads.push(n.to_string());
        }
    };
    for node in &g.nodes {
        for n in node.inputs.iter().flatten().filter_map(name) {
            push(n);
        }
        for sub in node.subgraphs() {
            for n in outer_reads(sub) {
                push(&n);
            }
        }
    }
    reads
}

/// The names a node's subgraphs read from the graphs around them.
fn node_outer_reads(node: &Node) -> Vec<String> {
    let mut reads: Vec<String> = Vec::new();
    for sub in node.subgraphs() {
        for n in outer_reads(sub) {
            if !reads.contains(&n) {
                reads.push(n);
            }
        }
    }
    reads
}

/// Whether a subgraph of `node`, or one nested in it that reads `removed` from outside, holds a value named `new`:
/// renaming `removed` to `new` there would clash.
fn can_update_implicit_input_name(node: &Node, removed: &str, new: &str) -> bool {
    for sub in node.subgraphs() {
        if sub.value_id(new).is_some() {
            return false;
        }
        for inner in &sub.nodes {
            if node_outer_reads(inner).iter().any(|n| n == removed)
                && !can_update_implicit_input_name(inner, removed, new)
            {
                return false;
            }
        }
    }
    true
}

/// Renames the value `removed` that `g` reads from outside to `new`, and in the subgraphs nested in it.
fn rename_outer_value(g: &mut Graph, removed: &str, new: &str) {
    let Some(id) = g.value_id(removed) else {
        return;
    };
    let written = g.inputs.contains(&id)
        || g.initializers.iter().any(|i| i.value == id)
        || g.nodes.iter().any(|n| n.outputs.contains(&Some(id)));
    if written {
        return;
    }
    g.values[id as usize].name = new.to_string();
    for node in &mut g.nodes {
        update_implicit_input_name(node, removed, new);
    }
}

/// The subgraphs of `node` read `new` where they read `removed` from outside.
pub(crate) fn update_implicit_input_name(node: &mut Node, removed: &str, new: &str) {
    for attr in &mut node.attributes {
        match &mut attr.value {
            crate::model::AttrValue::Graph(g) => rename_outer_value(g, removed, new),
            crate::model::AttrValue::Graphs(gs) => {
                for g in gs {
                    rename_outer_value(g, removed, new);
                }
            }
            _ => {}
        }
    }
}

impl Editor {
    /// The editor of a main graph.
    #[must_use]
    pub fn new(graph: Graph) -> Editor {
        Editor::with_outer_constants(graph, BTreeMap::new())
    }

    /// The editor of a subgraph, with the constant weights of the graphs around it by name.
    #[must_use]
    pub fn with_outer_constants(graph: Graph, outer_constants: BTreeMap<String, u32>) -> Editor {
        Editor {
            name: graph.name,
            values: graph.values,
            inputs: graph.inputs,
            outputs: graph.outputs,
            initializers: graph.initializers,
            nodes: graph.nodes.into_iter().map(Some).collect(),
            outer_constants,
        }
    }

    /// The graph, its nodes in topological order and without the values and weights nothing reads.
    #[must_use]
    pub fn into_graph(self) -> Graph {
        let order = self.topological_order();
        let mut slots = self.nodes;
        let nodes: Vec<Node> = order.iter().filter_map(|&i| slots[i].take()).collect();
        let mut read: BTreeSet<u32> = self.outputs.iter().copied().collect();
        read.extend(self.inputs.iter().copied());
        let mut outer: BTreeSet<String> = BTreeSet::new();
        for node in &nodes {
            read.extend(node.inputs.iter().flatten().copied());
            outer.extend(node_outer_reads(node));
        }
        let values = &self.values;
        let is_read = |v: u32| {
            read.contains(&v) || values.get(v as usize).is_some_and(|x| outer.contains(&x.name))
        };
        let initializers: Vec<Initializer> =
            self.initializers.into_iter().filter(|i| is_read(i.value)).collect();
        let mut keep: BTreeSet<u32> = read.clone();
        keep.extend(initializers.iter().map(|i| i.value));
        for node in &nodes {
            keep.extend(node.outputs.iter().flatten().copied());
        }
        let mut remap: BTreeMap<u32, u32> = BTreeMap::new();
        let mut kept = Vec::with_capacity(keep.len());
        for (i, v) in self.values.into_iter().enumerate() {
            let old = u32::try_from(i).unwrap_or(u32::MAX);
            if keep.contains(&old) {
                remap.insert(old, u32::try_from(kept.len()).unwrap_or(u32::MAX));
                kept.push(v);
            }
        }
        let map = |v: u32| remap.get(&v).copied().unwrap_or(v);
        let nodes = nodes
            .into_iter()
            .map(|mut n| {
                n.inputs = n.inputs.iter().map(|v| v.map(map)).collect();
                n.outputs = n.outputs.iter().map(|v| v.map(map)).collect();
                n
            })
            .collect();
        Graph {
            name: self.name,
            values: kept,
            inputs: self.inputs.iter().map(|&v| map(v)).collect(),
            outputs: self.outputs.iter().map(|&v| map(v)).collect(),
            initializers: initializers
                .into_iter()
                .map(|i| Initializer { value: map(i.value), tensor: i.tensor })
                .collect(),
            nodes,
        }
    }

    /// The node of an index, unless it was removed.
    #[must_use]
    pub fn node(&self, index: usize) -> Option<&Node> {
        self.nodes.get(index).and_then(Option::as_ref)
    }

    /// The node of an index, to change it.
    pub fn node_mut(&mut self, index: usize) -> Option<&mut Node> {
        self.nodes.get_mut(index).and_then(Option::as_mut)
    }

    /// Changes the node of an index with `edit`, as the original's `graph.GetNode(index)->...` on a node an optimizer
    /// found; an index with no node, removed or never added, is left as it is. The one place that tells the two apart,
    /// so the optimizers edit the nodes they matched without an `Option` of their own.
    pub fn edit_node(&mut self, index: usize, edit: impl FnOnce(&mut Node)) {
        if let Some(node) = self.node_mut(index) {
            edit(node);
        }
    }

    /// The indices of the nodes, in the order they were added.
    #[must_use]
    pub fn node_indices(&self) -> Vec<usize> {
        (0..self.nodes.len()).filter(|&i| self.nodes[i].is_some()).collect()
    }

    /// The nodes with their indices, in the order they were added.
    pub fn indexed_nodes(&self) -> impl Iterator<Item = (usize, &Node)> {
        self.nodes.iter().enumerate().filter_map(|(i, n)| n.as_ref().map(|n| (i, n)))
    }

    /// How many nodes the graph has.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.iter().filter(|n| n.is_some()).count()
    }

    /// Adds a node; its index.
    pub fn add_node(&mut self, node: Node) -> usize {
        self.nodes.push(Some(node));
        self.nodes.len() - 1
    }

    /// Removes a node, as the original's `Graph::RemoveNode`: the values it reads and writes stay.
    pub fn remove_node(&mut self, index: usize) -> bool {
        self.nodes.get_mut(index).and_then(Option::take).is_some()
    }

    /// The index of the value of a name.
    #[must_use]
    pub fn value_id(&self, name: &str) -> Option<u32> {
        self.values.iter().position(|v| v.name == name).and_then(|i| u32::try_from(i).ok())
    }

    /// The value of an index.
    #[must_use]
    pub fn value(&self, id: u32) -> Option<&Value> {
        self.values.get(id as usize)
    }

    /// The name of a value; empty for an index outside the graph.
    #[must_use]
    pub fn value_name(&self, id: u32) -> &str {
        self.value(id).map_or("", |v| v.name.as_str())
    }

    /// A name no value has, from `base`, as the original's `GenerateNodeArgName`.
    #[must_use]
    pub fn generate_value_name(&self, base: &str) -> String {
        if self.value_id(base).is_none() {
            return base.to_string();
        }
        (0..)
            .map(|n| format!("{base}_token_{n}"))
            .find(|n| self.value_id(n).is_none())
            .unwrap_or_default()
    }

    /// A name no node has, from `base`, as the original's `GenerateNodeName`.
    #[must_use]
    pub fn generate_node_name(&self, base: &str) -> String {
        let taken = |n: &str| self.nodes.iter().flatten().any(|node| node.name == n);
        if !taken(base) {
            return base.to_string();
        }
        (0..).map(|n| format!("{base}_token_{n}")).find(|n| !taken(n)).unwrap_or_default()
    }

    /// Adds a value with a free name from `base`; its index.
    pub fn add_value(&mut self, base: &str, ty: Option<ValueType>) -> u32 {
        let name = self.generate_value_name(base);
        self.values.push(Value { name, ty });
        u32::try_from(self.values.len() - 1).unwrap_or(u32::MAX)
    }

    /// Adds a weight to the table and a value of the graph that is it, with a free name from `base`; the value.
    pub fn add_initializer(
        &mut self,
        weights: &mut Vec<Weight<'_>>,
        base: &str,
        dtype: DataType,
        dims: Vec<usize>,
        data: Vec<u8>,
    ) -> u32 {
        let shape = SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).ok();
        let value = self.add_value(base, Some(ValueType { dtype, shape }));
        let name = self.value_name(value).to_string();
        let tensor = u32::try_from(weights.len()).unwrap_or(u32::MAX);
        weights.push(Weight { name, dtype, dims, data: Cow::Owned(data) });
        self.initializers.push(Initializer { value, tensor });
        value
    }

    /// The values of this graph the subgraphs of a node read, in the order they are first read.
    #[must_use]
    pub fn implicit_inputs(&self, index: usize) -> Vec<u32> {
        self.node(index).map_or_else(Vec::new, |node| {
            node_outer_reads(node).iter().filter_map(|n| self.value_id(n)).collect()
        })
    }

    /// The node that writes a value and its output, if a node does.
    #[must_use]
    pub fn producer(&self, value: u32) -> Option<(usize, usize)> {
        self.nodes.iter().enumerate().find_map(|(i, n)| {
            let k = n.as_ref()?.outputs.iter().position(|o| *o == Some(value))?;
            Some((i, k))
        })
    }

    /// The nodes that read a value, as an input or through a subgraph.
    #[must_use]
    pub fn consumers(&self, value: u32) -> Vec<usize> {
        self.node_indices()
            .into_iter()
            .filter(|&i| {
                self.nodes[i].as_ref().is_some_and(|n| n.inputs.contains(&Some(value)))
                    || self.implicit_inputs(i).contains(&value)
            })
            .collect()
    }

    /// The edges that leave a node.
    #[must_use]
    pub fn output_edges(&self, index: usize) -> Vec<Edge> {
        let Some(node) = self.node(index) else {
            return Vec::new();
        };
        let mut edges = Vec::new();
        for (k, out) in node.outputs.iter().enumerate() {
            let Some(value) = *out else { continue };
            edges.extend(self.edges_of(index, k, value));
        }
        edges
    }

    /// The edges that leave output `output` of a node.
    #[must_use]
    pub fn output_edges_of(&self, index: usize, output: usize) -> Vec<Edge> {
        self.output_edges(index).into_iter().filter(|e| e.src_output == output).collect()
    }

    fn edges_of(&self, src: usize, src_output: usize, value: u32) -> Vec<Edge> {
        let mut edges = Vec::new();
        for (dst, node) in self.indexed_nodes() {
            for (j, input) in node.inputs.iter().enumerate() {
                if *input == Some(value) {
                    edges.push(Edge { src, src_output, dst, dst_input: j, value });
                }
            }
            if let Some(p) = self.implicit_inputs(dst).iter().position(|&v| v == value) {
                edges.push(Edge { src, src_output, dst, dst_input: node.inputs.len() + p, value });
            }
        }
        edges
    }

    /// The edges that reach a node: its inputs, explicit and implicit, that a node writes.
    #[must_use]
    pub fn input_edges(&self, index: usize) -> Vec<Edge> {
        let Some(node) = self.node(index) else {
            return Vec::new();
        };
        let explicit = node.inputs.iter().copied();
        let implicit = self.implicit_inputs(index).into_iter().map(Some);
        explicit
            .chain(implicit)
            .enumerate()
            .filter_map(|(j, v)| {
                let value = v?;
                let (src, src_output) = self.producer(value)?;
                Some(Edge { src, src_output, dst: index, dst_input: j, value })
            })
            .collect()
    }

    /// The node that writes input `input` of a node, if one does.
    #[must_use]
    pub fn input_node(&self, index: usize, input: usize) -> Option<usize> {
        self.input_edges(index).iter().find(|e| e.dst_input == input).map(|e| e.src)
    }

    /// Node `index`, which `transformer` found in the graph before; an error of the transformer when it is gone.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when the graph has no node `index`.
    pub fn found_node(&self, index: usize, transformer: &str) -> Result<&Node, OptimizeError> {
        found(self.node(index), transformer)
    }

    /// The node that writes input `input` of a node, with its index and the output it writes it at, if one does.
    #[must_use]
    pub fn input_source(&self, index: usize, input: usize) -> Option<(usize, usize, &Node)> {
        let edge = self.input_edges(index).into_iter().find(|e| e.dst_input == input)?;
        self.node(edge.src).map(|n| (edge.src, edge.src_output, n))
    }

    /// Node `index` when it is operator `op` of `domain` with a schema of one of `versions`.
    #[must_use]
    pub fn op_node(&self, index: usize, op: &str, versions: &[i64], domain: &str) -> Option<&Node> {
        self.node(index).filter(|n| is_supported_optype_version_and_domain(n, op, versions, domain))
    }

    /// The node that writes input `input` of a node, with its index, if one does.
    #[must_use]
    pub fn input_node_ref(&self, index: usize, input: usize) -> Option<(usize, &Node)> {
        let src = self.input_node(index, input)?;
        self.node(src).map(|n| (src, n))
    }

    /// The node that alone reads a node, with its index, when exactly one edge leaves the node.
    #[must_use]
    pub fn single_reader(&self, index: usize) -> Option<(usize, &Node)> {
        let edges = self.output_edges(index);
        let [edge] = edges.as_slice() else { return None };
        self.node(edge.dst).map(|n| (edge.dst, n))
    }

    /// Whether a value is an input of the graph.
    #[must_use]
    pub fn is_graph_input(&self, value: u32) -> bool {
        self.inputs.contains(&value)
    }

    /// Whether a value is an output of the graph.
    #[must_use]
    pub fn is_graph_output(&self, value: u32) -> bool {
        self.outputs.contains(&value)
    }

    /// The outputs of a node that are outputs of the graph.
    #[must_use]
    pub fn node_outputs_in_graph_outputs(&self, index: usize) -> Vec<usize> {
        self.node(index).map_or_else(Vec::new, |n| {
            (0..n.outputs.len())
                .filter(|&k| n.outputs[k].is_some_and(|v| self.is_graph_output(v)))
                .collect()
        })
    }

    /// Whether a set of nodes can go together, a fused node writing the values of `taken_over`: no other value they
    /// write is an output of the graph or is read by a node outside the set.
    #[must_use]
    pub fn reads_stay_inside(&self, nodes: &[usize], taken_over: &[Option<u32>]) -> bool {
        nodes.iter().filter_map(|&n| self.node(n)).all(|node| {
            node.outputs.iter().flatten().filter(|v| !taken_over.contains(&Some(**v))).all(|&v| {
                !self.is_graph_output(v) && self.consumers(v).iter().all(|c| nodes.contains(c))
            })
        })
    }

    /// Whether a node writes an output of the graph.
    #[must_use]
    pub fn node_produces_graph_output(&self, index: usize) -> bool {
        !self.node_outputs_in_graph_outputs(index).is_empty()
    }

    /// The tensor of the weight a value is, if it is one.
    #[must_use]
    pub fn initializer_tensor(&self, value: u32) -> Option<u32> {
        self.initializers.iter().find(|i| i.value == value).map(|i| i.tensor)
    }

    fn defines(&self, value: u32) -> bool {
        self.is_graph_input(value)
            || self.initializer_tensor(value).is_some()
            || self.producer(value).is_some()
    }

    /// The tensor of the constant weight of a name: a weight of this graph that is not a graph input, or, when
    /// `check_outer_scope`, one of the graphs around it that this graph does not write.
    #[must_use]
    pub fn constant_initializer(&self, name: &str, check_outer_scope: bool) -> Option<u32> {
        if let Some(value) = self.value_id(name) {
            if let Some(tensor) = self.initializer_tensor(value) {
                return (!self.is_graph_input(value)).then_some(tensor);
            }
            if self.defines(value) {
                return None;
            }
        }
        if check_outer_scope { self.outer_constants.get(name).copied() } else { None }
    }

    /// The constant weight a value is, by [`Editor::constant_initializer`], looking at the graphs around this one.
    #[must_use]
    pub fn constant_value(&self, value: Option<u32>) -> Option<u32> {
        self.constant_initializer(self.value_name(value?), true)
    }

    /// The constant weights the subgraphs of this graph see, by name.
    #[must_use]
    pub fn constants_for_subgraphs(&self) -> BTreeMap<String, u32> {
        let mut constants: BTreeMap<String, u32> = self
            .outer_constants
            .iter()
            .filter(|(name, _)| self.value_id(name).is_none_or(|v| !self.defines(v)))
            .map(|(n, &t)| (n.clone(), t))
            .collect();
        for init in &self.initializers {
            if !self.is_graph_input(init.value) {
                constants.insert(self.value_name(init.value).to_string(), init.tensor);
            }
        }
        constants
    }

    /// Whether an output of a node is read by another node.
    #[must_use]
    pub fn is_output_used(&self, index: usize, output: usize) -> bool {
        !self.output_edges_of(index, output).is_empty()
    }

    /// The single output of a node that is read or is a graph output: `None` when two are; `Some(None)` when none is.
    fn only_one_output_used(&self, index: usize) -> Option<Option<usize>> {
        let mut first = None;
        for edge in self.output_edges(index) {
            match first {
                None => first = Some(edge.src_output),
                Some(k) if k != edge.src_output => return None,
                Some(_) => {}
            }
        }
        let graph_outputs = self.node_outputs_in_graph_outputs(index);
        match graph_outputs.as_slice() {
            [] => Some(first),
            [k] => match first {
                Some(f) => (f == *k).then_some(first),
                None => Some(Some(*k)),
            },
            _ => None,
        }
    }

    fn can_update_implicit_input_names(&self, edges: &[Edge], new_name: &str) -> bool {
        // The edges of a graph reach nodes it holds.
        edges.iter().all(|e| {
            self.node(e.dst).is_none_or(|dst| {
                e.dst_input < dst.inputs.len()
                    || can_update_implicit_input_name(dst, self.value_name(e.value), new_name)
            })
        })
    }

    /// A node that can be removed and its readers wired to its input, as the original's `CanRemoveNode`: one output
    /// is read, none is a graph output, and the node has one input from a node, or a single input. The answer is the
    /// way [`Editor::remove_node_and_merge`] removes it.
    #[must_use]
    pub fn removable_node(&self, index: usize) -> Option<RemovableNode> {
        let node = self.node(index)?;
        if self.only_one_output_used(index).is_none() || self.node_produces_graph_output(index) {
            return None;
        }
        let edges = self.input_edges(index);
        let (merge, value) = if let [edge] = edges.as_slice() {
            (Merge::Edge { src: edge.src, src_output: edge.src_output }, edge.value)
        } else if let [input] = node.inputs.as_slice() {
            let value = (*input)?;
            (Merge::Value(value), value)
        } else {
            return None;
        };
        self.can_update_implicit_input_names(&self.output_edges(index), self.value_name(value))
            .then_some(RemovableNode { index, merge })
    }

    /// Whether [`Editor::removable_node`] finds a node removable.
    #[must_use]
    pub fn can_remove_node(&self, index: usize) -> bool {
        self.removable_node(index).is_some()
    }

    /// Removes a node [`Editor::removable_node`] found removable, with no edit of the graph since, and wires the
    /// readers of its read output to its input, as the original's `RemoveNode`.
    pub fn remove_node_and_merge(&mut self, node: RemovableNode) {
        let RemovableNode { index, merge } = node;
        match merge {
            Merge::Edge { src, src_output } => {
                // A node whose outputs nothing reads has no reader to wire.
                if let Some(first) = self.output_edges(index).first() {
                    let output = first.src_output;
                    self.replace_downstream_node_input(index, output, src, src_output);
                }
                self.remove_node(index);
            }
            Merge::Value(value) => {
                self.replace_node_with_initializer(index, value);
            }
        }
    }

    /// Whether a node can give way to the weight `name`, as the original's `CanReplaceNodeWithInitializer`.
    #[must_use]
    pub fn can_replace_node_with_initializer(&self, index: usize, name: &str) -> bool {
        let (Some(Some(output)), Some(node)) = (self.only_one_output_used(index), self.node(index))
        else {
            return false;
        };
        let changing = node.outputs[output].is_none_or(|v| self.value_name(v) != name);
        // A node with two outputs of the graph has no single output in use, refused above.
        if changing && self.node_produces_graph_output(index) {
            return false;
        }
        !changing || self.can_update_implicit_input_names(&self.output_edges(index), name)
    }

    /// Removes a node and has its readers read `replacement`, as the original's `ReplaceNodeWithInitializer`.
    pub fn replace_node_with_initializer(&mut self, index: usize, replacement: u32) -> bool {
        let edges = self.output_edges(index);
        self.remove_node(index);
        self.rewire(&edges, replacement);
        true
    }

    /// The readers of the edges read `value`: an explicit input in place, an implicit one by renaming it in the
    /// subgraphs.
    fn rewire(&mut self, edges: &[Edge], value: u32) {
        let new_name = self.value_name(value).to_string();
        for e in edges {
            let old_name = self.value_name(e.value).to_string();
            self.edit_node(e.dst, |dst| {
                if e.dst_input < dst.inputs.len() {
                    dst.inputs[e.dst_input] = Some(value);
                } else {
                    update_implicit_input_name(dst, &old_name, &new_name);
                }
            });
        }
    }

    /// The readers of output `output` of a node read output `replacement_output` of `replacement` instead, as the
    /// original's `ReplaceDownstreamNodeInput`.
    pub fn replace_downstream_node_input(
        &mut self,
        index: usize,
        output: usize,
        replacement: usize,
        replacement_output: usize,
    ) {
        let edges = self.output_edges_of(index, output);
        let Some(Some(value)) =
            self.node(replacement).and_then(|n| n.outputs.get(replacement_output).copied())
        else {
            return;
        };
        self.rewire(&edges, value);
    }

    /// Input `input` of a node reads `value`; missing optional inputs before it stay missing.
    pub fn replace_node_input(&mut self, index: usize, input: usize, value: u32) {
        self.edit_node(index, |node| {
            if node.inputs.len() <= input {
                node.inputs.resize(input + 1, None);
            }
            node.inputs[input] = Some(value);
        });
    }

    /// The first node takes the outputs of the second, which goes away, as the original's `FinalizeNodeFusion`.
    pub fn finalize_node_fusion(&mut self, first: usize, second: usize) {
        let outputs = self.node(second).map(|n| n.outputs.clone()).unwrap_or_default();
        self.remove_node(second);
        self.edit_node(first, |node| node.outputs = outputs);
    }

    /// Whether [`Editor::finalize_fusion`] may take `nodes`: only their last one's outputs may have readers outside them.
    #[must_use]
    pub fn can_finalize_fusion(&self, nodes: &[usize]) -> bool {
        let outputs =
            nodes.last().and_then(|&n| self.node(n)).map(|n| n.outputs.clone()).unwrap_or_default();
        self.reads_stay_inside(nodes, &outputs)
    }

    /// `end` takes the outputs of the last of `nodes`, which all go away, as the original's `FinalizeNodeFusion` over
    /// several nodes. The node that starts the replacement already reads what the first of `nodes` read: the input
    /// edges the original moves are its input values here.
    pub fn finalize_fusion(&mut self, nodes: &[usize], end: usize) {
        let outputs =
            nodes.last().and_then(|&n| self.node(n)).map(|n| n.outputs.clone()).unwrap_or_default();
        for &n in nodes {
            self.remove_node(n);
        }
        self.edit_node(end, |node| node.outputs = outputs);
    }

    /// The nodes of a path of edges from a node, one per step, each step matched by exactly one edge, as the
    /// original's `FindPath`: up through input edges or down through output edges.
    #[must_use]
    pub fn find_path(
        &self,
        index: usize,
        is_input_edge: bool,
        edges_to_match: &[EdgeEndToMatch],
    ) -> Option<Vec<usize>> {
        let mut current = index;
        let mut path = Vec::with_capacity(edges_to_match.len());
        for step in edges_to_match {
            current = self.find_step(current, is_input_edge, step)?;
            path.push(current);
        }
        Some(path)
    }

    /// [`Self::find_path`] of a path of a known length, as an array of its nodes.
    #[must_use]
    pub fn find_path_of<const N: usize>(
        &self,
        index: usize,
        is_input_edge: bool,
        edges_to_match: &[EdgeEndToMatch; N],
    ) -> Option<[usize; N]> {
        let mut current = index;
        let mut path = [0; N];
        for (slot, step) in path.iter_mut().zip(edges_to_match) {
            current = self.find_step(current, is_input_edge, step)?;
            *slot = current;
        }
        Some(path)
    }

    /// The one node a step of [`Self::find_path`] reaches from `current`.
    fn find_step(
        &self,
        current: usize,
        is_input_edge: bool,
        step: &EdgeEndToMatch,
    ) -> Option<usize> {
        let edges =
            if is_input_edge { self.input_edges(current) } else { self.output_edges(current) };
        let mut found = None;
        for e in edges {
            let other = if is_input_edge { e.src } else { e.dst };
            let node = self.node(other)?;
            if e.src_output == step.src_arg_index
                && e.dst_input == step.dst_arg_index
                && node.op_type == step.op_type
                && matches_op_since_version(node, step.versions)
                && matches_op_set_domain(node, step.domain)
            {
                if found.is_some() {
                    return None;
                }
                found = Some(other);
            }
        }
        found
    }

    /// The order the nodes run in: each after the nodes that write what it reads, the first added first otherwise.
    #[must_use]
    pub fn topological_order(&self) -> Vec<usize> {
        let live = self.node_indices();
        let mut writer: BTreeMap<u32, usize> = BTreeMap::new();
        for &i in &live {
            for &v in self.nodes[i].iter().flat_map(|n| n.outputs.iter().flatten()) {
                writer.insert(v, i);
            }
        }
        // The writers each live node waits for, by node index.
        let mut pending: Vec<usize> = vec![0; self.nodes.len()];
        let mut readers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &i in &live {
            let mut deps: BTreeSet<usize> = BTreeSet::new();
            let explicit = self.nodes[i].iter().flat_map(|n| n.inputs.iter().flatten().copied());
            for v in explicit.chain(self.implicit_inputs(i)) {
                if let Some(&w) = writer.get(&v)
                    && w != i
                {
                    deps.insert(w);
                }
            }
            pending[i] = deps.len();
            for d in deps {
                readers.entry(d).or_default().push(i);
            }
        }
        let mut ready: BTreeSet<usize> =
            live.iter().copied().filter(|&i| pending[i] == 0).collect();
        let mut order = Vec::with_capacity(live.len());
        while let Some(i) = ready.pop_first() {
            order.push(i);
            for &r in readers.get(&i).map_or(&[][..], Vec::as_slice) {
                pending[r] -= 1;
                if pending[r] == 0 {
                    ready.insert(r);
                }
            }
        }
        // A cycle: the rest in the order they were added, for the check of the load to refuse.
        for i in live {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        order
    }
}

/// The version of the schema a node resolves to.
#[must_use]
pub fn since_version(node: &Node) -> Option<i64> {
    resolve(node).ok().map(|r| r.schema.since_version)
}

/// Whether the schema of a node is of one of `versions`.
#[must_use]
pub fn matches_op_since_version(node: &Node, versions: &[i64]) -> bool {
    since_version(node).is_some_and(|v| versions.contains(&v))
}

/// Whether a node is of `domain`.
#[must_use]
pub fn matches_op_set_domain(node: &Node, domain: &str) -> bool {
    normalize_domain(&node.domain) == normalize_domain(domain)
}

/// Whether a node is operator `op_type` of `domain` with a schema of one of `versions`.
#[must_use]
pub fn is_supported_optype_version_and_domain(
    node: &Node,
    op_type: &str,
    versions: &[i64],
    domain: &str,
) -> bool {
    node.op_type == op_type
        && matches_op_set_domain(node, domain)
        && matches_op_since_version(node, versions)
}

/// The standard operators whose result is not a function of their inputs.
const NON_DETERMINISTIC_STANDARD_OPS: [&str; 6] = [
    "RandomUniform",
    "RandomNormal",
    "RandomUniformLike",
    "RandomNormalLike",
    "Multinomial",
    "Dropout",
];
/// The operators of the original's own domain whose result is a function of their inputs.
const DETERMINISTIC_CONTRIB_OPS: [&str; 2] = ["QuantizeLinear", "DequantizeLinear"];

/// Whether an operator's result is a function of its inputs alone; an operator of another domain is taken as not.
#[must_use]
pub fn is_operation_deterministic(domain: &str, op_type: &str) -> bool {
    let domain = normalize_domain(domain);
    if domain == normalize_domain(teseladb_names::ONNX_DOMAIN_DEFAULT) {
        return !NON_DETERMINISTIC_STANDARD_OPS.contains(&op_type);
    }
    if domain == normalize_domain(teseladb_names::ONNX_DOMAIN_CONTRIB) {
        return DETERMINISTIC_CONTRIB_OPS.contains(&op_type);
    }
    false
}

impl Editor {
    /// Whether a node writes no graph output and has `expected` edges out, as the original's `CheckOutputEdges`.
    #[must_use]
    pub fn check_output_edges(&self, index: usize, expected: usize) -> bool {
        !self.node_produces_graph_output(index) && self.output_edges(index).len() == expected
    }
}

/// Whether a value is a scalar: of no dimension, or of one dimension of size 1.
#[must_use]
pub fn is_scalar(value: &Value) -> bool {
    let Some(shape) = value.ty.as_ref().and_then(|t| t.shape.as_ref()) else {
        return false;
    };
    match shape.dims() {
        [] => true,
        [d] => *d == Dim::Value(1),
        _ => false,
    }
}

/// Whether an integer attribute of a node has the value `expected`.
#[must_use]
pub fn is_attribute_with_expected_value(node: &Node, name: &str, expected: i64) -> bool {
    node.attribute(name).and_then(crate::model::Attribute::as_int) == Some(expected)
}

/// The elements of an integer weight of 32 or 64 bits, widened.
#[must_use]
pub fn weight_i64s(weight: &Weight<'_>) -> Option<Vec<i64>> {
    match weight.dtype {
        DataType::I64 => {
            Some(weight.data.as_chunks::<8>().0.iter().map(|c| i64::from_le_bytes(*c)).collect())
        }
        DataType::I32 => Some(
            weight
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| i64::from(i32::from_le_bytes(*c)))
                .collect(),
        ),
        _ => None,
    }
}

/// Something `transformer` found in the graph before (a node, its input, an edge); an error of the transformer when
/// it is gone.
///
/// # Errors
///
/// [`OptimizeError`] when `value` is `None`.
pub fn found<T>(value: Option<T>, transformer: &str) -> Result<T, OptimizeError> {
    value.ok_or_else(|| OptimizeError::new(transformer, "the node it found is gone"))
}

/// The elements of a numeric weight as `f64`.
#[must_use]
pub fn weight_f64s(weight: &Weight<'_>) -> Vec<f64> {
    let d = &weight.data;
    let mut out = Vec::new();
    let size = weight.dtype.size();
    for c in d.chunks_exact(size) {
        let mut b = [0u8; 8];
        b[..size].copy_from_slice(c);
        let v = match weight.dtype {
            DataType::Bool | DataType::U8 => f64::from(c[0]),
            DataType::I8 => f64::from(i8::from_le_bytes([c[0]])),
            DataType::I16 => f64::from(i16::from_le_bytes([b[0], b[1]])),
            DataType::U16 => f64::from(u16::from_le_bytes([b[0], b[1]])),
            DataType::I32 => f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            DataType::U32 => f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            DataType::I64 => i64::from_le_bytes(b) as f64,
            DataType::U64 => u64::from_le_bytes(b) as f64,
            DataType::F32 => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            DataType::F64 => f64::from_le_bytes(b),
        };
        out.push(v);
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "graph_edit_tests.rs"]
mod tests;
