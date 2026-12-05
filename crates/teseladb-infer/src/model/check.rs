// Origin: e38eed7c0199b8e35bfa5795398b36e2175286b5c4908f1790c1584679610790
// Origin: be871389f6f4c1382a399e849c2b72ceb0fd724bc455e9e91704a984861cd76d
//! The checks of structure and of limits of a graph (026 FR-119, FR-120), from the format's checker and the
//! original's graph resolution, as `contracts/graph-runtime.md` («Carga y preparación en el nodo», step 1) asks.
//!
//! A graph passes when its nodes are in topological order: each value is written once (as an input, a weight or an
//! output of one node; a weight may back an input) and each node reads only values written before it or, in a
//! subgraph, values of the graphs around it that are written before the node that holds the subgraph. Its outputs are
//! written, and a subgraph has outputs and does not return a value of the graph around it as its own. No two nodes of
//! a graph share a name. Every index of a value is inside its graph and every index of a tensor is inside the table of
//! tensors of the model file. And the limits hold: nodes with their subgraphs, depth of subgraphs, weights, and bytes
//! of a tensor kept in a node, which must also match its type and dimensions.

use std::collections::BTreeSet;

use super::GraphError;
use super::attribute::{AttrValue, MAX_INLINE_TENSOR_BYTES, TensorValue};
use super::graph::{Graph, Model, Value};
use super::node::Node;

/// The limits of a graph (`contracts/graph-runtime.md`, «Límites»).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphLimits {
    /// Most nodes, subgraphs included.
    pub max_nodes: usize,
    /// Deepest nesting of subgraphs under the main graph.
    pub max_subgraph_depth: usize,
    /// Most tensors in the table of the model file.
    pub max_tensors: usize,
    /// Most bytes of a tensor kept in a node.
    pub max_attribute_bytes: usize,
    /// Most bytes of the graph section.
    pub max_section_bytes: usize,
}

impl Default for GraphLimits {
    fn default() -> GraphLimits {
        GraphLimits {
            max_nodes: 100_000,
            max_subgraph_depth: 8,
            max_tensors: 100_000,
            max_attribute_bytes: MAX_INLINE_TENSOR_BYTES,
            max_section_bytes: 64 << 20,
        }
    }
}

/// Checks a model whose weights point into a table of `tensor_count` tensors.
///
/// # Errors
///
/// [`GraphError`] for the first check that fails.
pub fn check_model(
    model: &Model,
    tensor_count: usize,
    limits: &GraphLimits,
) -> Result<(), GraphError> {
    if tensor_count > limits.max_tensors {
        return Err(GraphError::TooManyTensors { limit: limits.max_tensors });
    }
    let mut check = Check { tensor_count, limits, nodes: 0 };
    check.graph(&model.graph, &BTreeSet::new(), 0)
}

struct Check<'l> {
    tensor_count: usize,
    limits: &'l GraphLimits,
    nodes: usize,
}

fn value(g: &Graph, id: u32) -> Result<&Value, GraphError> {
    g.value(id).ok_or_else(|| GraphError::ValueOutOfRange { graph: g.name.clone(), index: id })
}

impl Check<'_> {
    fn graph<'a>(
        &mut self,
        g: &'a Graph,
        outer: &BTreeSet<&'a str>,
        depth: usize,
    ) -> Result<(), GraphError> {
        if depth > self.limits.max_subgraph_depth {
            return Err(GraphError::SubgraphTooDeep { limit: self.limits.max_subgraph_depth });
        }
        let n = g.values.len();
        // The values some node writes: a read of one of them before its node is out of order, never from outside.
        let mut node_written = vec![false; n];
        for id in g.nodes.iter().flat_map(|node| node.outputs.iter().flatten()) {
            value(g, *id)?;
            node_written[*id as usize] = true;
        }
        let mut written = vec![false; n];
        let mut visible: BTreeSet<&str> = outer.clone();
        let twice = |v: &Value| GraphError::ValueWrittenTwice { value: v.name.clone() };
        for &id in &g.inputs {
            let v = value(g, id)?;
            if written[id as usize] {
                return Err(twice(v));
            }
            written[id as usize] = true;
            visible.insert(&v.name);
        }
        let mut weights = vec![false; n];
        for init in &g.initializers {
            let v = value(g, init.value)?;
            if init.tensor as usize >= self.tensor_count {
                return Err(GraphError::WeightOutOfTable {
                    value: v.name.clone(),
                    index: init.tensor,
                    count: self.tensor_count,
                });
            }
            let id = init.value as usize;
            // A weight may back a graph input, once.
            if weights[id] || (written[id] && !g.inputs.contains(&init.value)) {
                return Err(twice(v));
            }
            weights[id] = true;
            written[id] = true;
            visible.insert(&v.name);
        }
        let mut names = BTreeSet::new();
        for node in &g.nodes {
            self.nodes += 1;
            if self.nodes > self.limits.max_nodes {
                return Err(GraphError::TooManyNodes { limit: self.limits.max_nodes });
            }
            if !node.name.is_empty() && !names.insert(node.name.as_str()) {
                return Err(GraphError::DuplicateNodeName { node: node.name.clone() });
            }
            for &id in node.inputs.iter().flatten() {
                let v = value(g, id)?;
                let from_outside = !node_written[id as usize] && outer.contains(v.name.as_str());
                if !written[id as usize] && !from_outside {
                    return Err(GraphError::ReadBeforeWritten {
                        node: node.label().to_string(),
                        value: v.name.clone(),
                    });
                }
            }
            self.attributes(node)?;
            for sub in node.subgraphs() {
                self.graph(sub, &visible, depth + 1)?;
            }
            for &id in node.outputs.iter().flatten() {
                let v = value(g, id)?;
                if written[id as usize] {
                    return Err(twice(v));
                }
                written[id as usize] = true;
                visible.insert(&v.name);
            }
        }
        if depth > 0 && g.outputs.is_empty() {
            return Err(GraphError::NoOutputs { graph: g.name.clone() });
        }
        for &id in &g.outputs {
            let v = value(g, id)?;
            if written[id as usize] {
                continue;
            }
            if depth > 0 && outer.contains(v.name.as_str()) {
                return Err(GraphError::OuterScopeOutput { value: v.name.clone() });
            }
            return Err(GraphError::OutputNotWritten { value: v.name.clone() });
        }
        Ok(())
    }

    fn attributes(&self, node: &Node) -> Result<(), GraphError> {
        for a in &node.attributes {
            let tensors: &[TensorValue] = match &a.value {
                AttrValue::Tensor(t) => std::slice::from_ref(t),
                AttrValue::Tensors(ts) => ts,
                _ => &[],
            };
            for t in tensors {
                match t {
                    TensorValue::Inline { dtype, dims, data } => {
                        if data.len() > self.limits.max_attribute_bytes {
                            return Err(GraphError::AttributeTooLarge {
                                node: node.label().to_string(),
                                attribute: a.name.clone(),
                                len: data.len(),
                            });
                        }
                        let expected = dims
                            .iter()
                            .try_fold(dtype.size(), |acc, &d| acc.checked_mul(d))
                            .filter(|&e| e == data.len());
                        if expected.is_none() {
                            return Err(GraphError::TensorLength {
                                node: node.label().to_string(),
                                attribute: a.name.clone(),
                            });
                        }
                    }
                    TensorValue::Table(index) => {
                        if *index as usize >= self.tensor_count {
                            return Err(GraphError::WeightOutOfTable {
                                value: format!("{}/{}", node.label(), a.name),
                                index: *index,
                                count: self.tensor_count,
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
