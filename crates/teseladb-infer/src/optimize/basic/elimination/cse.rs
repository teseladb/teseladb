// Origin: 0a3dbcd36610d07d24ebcbb34374b4131e77237dc59b55df47458bde85146127
// Origin: db89d5bba0877705a32d3c26b7c9e11d17e8a4884931062cd5cd75a78c6389d2
//! The common subexpression elimination (026 FR-126), from the original's: nodes of the same operator, attributes and
//! inputs compute the same values, so the readers of the later ones read the first one's and the later ones go.
//!
//! Each value has an equivalence class: a graph input, a weight or a missing input is a class of its own; an output of
//! a node is the class of its operator, domain, input classes, attributes and output index. A node with subgraphs, of
//! an operator whose result is not a function of its inputs, or a DequantizeLinear, has a class no other node shares.
//! The first value of a class, in topological order, represents it. An output that is a graph output keeps its node.

use std::collections::BTreeMap;

use crate::model::{AttrValue, Attribute, TensorValue, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_operation_deterministic};
use crate::optimize::rule::{GraphTransformer, recurse};

/// The name of the transformer.
const NAME: &str = "CommonSubexpressionElimination";

/// Removes the nodes that compute what an earlier node computes.
#[derive(Clone, Copy, Debug, Default)]
pub struct CommonSubexpressionElimination;

/// What an equivalence class of an output is made of, but its attributes: those are compared with the node's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct OpKey {
    op_type: String,
    domain: String,
    inputs: Vec<usize>,
    output: usize,
    discriminator: usize,
}

/// The first value of a class: the value, and the node and output that write it.
#[derive(Clone, Copy, Debug)]
struct Representative {
    value: Option<u32>,
    node: usize,
    output: Option<usize>,
}

fn tensor_equal(lhs: &TensorValue, rhs: &TensorValue) -> bool {
    match (lhs, rhs) {
        (
            TensorValue::Inline { dtype: a, dims: da, data: xa },
            TensorValue::Inline { dtype: b, dims: db, data: xb },
        ) => a == b && da.as_slice() == [1] && db.as_slice() == [1] && xa == xb,
        _ => false,
    }
}

/// Whether two attributes are equal as the original compares them: graphs, types, lists of tensors and tensors of
/// more than one element never are.
fn attribute_equal(lhs: &Attribute, rhs: &Attribute) -> bool {
    if lhs.name != rhs.name {
        return false;
    }
    match (&lhs.value, &rhs.value) {
        (AttrValue::Float(a), AttrValue::Float(b)) => a == b,
        (AttrValue::Int(a), AttrValue::Int(b)) => a == b,
        (AttrValue::String(a), AttrValue::String(b)) => a == b,
        (AttrValue::Floats(a), AttrValue::Floats(b)) => a == b,
        (AttrValue::Ints(a), AttrValue::Ints(b)) => a == b,
        (AttrValue::Strings(a), AttrValue::Strings(b)) => a == b,
        (AttrValue::Tensor(a), AttrValue::Tensor(b)) => tensor_equal(a, b),
        _ => false,
    }
}

fn same_attributes(lhs: &[Attribute], rhs: &[Attribute]) -> bool {
    lhs.len() == rhs.len() && lhs.iter().zip(rhs).all(|(a, b)| attribute_equal(a, b))
}

fn is_node_supported(graph: &Editor, node: usize) -> bool {
    graph.node(node).is_some_and(|n| {
        n.subgraphs().next().is_none()
            && is_operation_deterministic(&n.domain, &n.op_type)
            && n.op_type != "DequantizeLinear"
    })
}

/// The classes of a graph being worked out.
#[derive(Default)]
struct Classes {
    representatives: Vec<Representative>,
    of_value: BTreeMap<Option<u32>, usize>,
    of_op: BTreeMap<OpKey, Vec<usize>>,
    missing: Option<usize>,
}

impl Classes {
    fn add(&mut self, rep: Representative) -> usize {
        self.representatives.push(rep);
        self.representatives.len() - 1
    }

    /// The class of an input: that of the value, or a new class of a value no node writes.
    fn input(&mut self, value: Option<u32>) -> usize {
        if value.is_none() {
            if let Some(c) = self.missing {
                return c;
            }
            let c = self.add(Representative { value: None, node: 0, output: None });
            self.missing = Some(c);
            return c;
        }
        if let Some(&c) = self.of_value.get(&value) {
            return c;
        }
        let c = self.add(Representative { value, node: 0, output: None });
        self.of_value.insert(value, c);
        c
    }
}

impl GraphTransformer for CommonSubexpressionElimination {
    fn name(&self) -> &str {
        NAME
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let order = graph.topological_order();
        let mut modified = false;
        let mut classes = Classes::default();
        let mut unique_discriminator = 1usize;
        // Neither loop removes a node but the one it is on, so each finds every node of the order.
        for &index in &order {
            if graph.found_node(index, NAME)?.op_type == "EPContext" {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            let node = graph.found_node(index, NAME)?;
            let mut inputs: Vec<usize> = node.inputs.iter().map(|&v| classes.input(v)).collect();
            while inputs.last().is_some_and(|&c| Some(c) == classes.missing) {
                inputs.pop();
            }
            let discriminator = if is_node_supported(graph, index) {
                0
            } else {
                unique_discriminator += 1;
                unique_discriminator
            };
            for (output, value) in node.outputs.iter().enumerate() {
                let Some(value) = *value else { continue };
                let key = OpKey {
                    op_type: node.op_type.clone(),
                    domain: node.domain.clone(),
                    inputs: inputs.clone(),
                    output,
                    discriminator,
                };
                let found = classes.of_op.get(&key).and_then(|candidates| {
                    candidates.iter().copied().find(|&c| {
                        let rep = classes.representatives[c].node;
                        graph
                            .node(rep)
                            .is_some_and(|r| same_attributes(&r.attributes, &node.attributes))
                    })
                });
                let class = match found {
                    Some(c) => c,
                    None => {
                        let c = classes.add(Representative {
                            value: Some(value),
                            node: index,
                            output: Some(output),
                        });
                        classes.of_op.entry(key).or_default().push(c);
                        c
                    }
                };
                classes.of_value.insert(Some(value), class);
            }
        }
        for &index in &order {
            let node = graph.found_node(index, NAME)?;
            if node.op_type == "EPContext" {
                continue;
            }
            let outputs = node.outputs.clone();
            let mut replaced = false;
            for (output, value) in outputs.into_iter().enumerate() {
                let Some(value) = value else { continue };
                let Some(&class) = classes.of_value.get(&Some(value)) else { continue };
                let rep = classes.representatives[class];
                if rep.value == Some(value) || graph.is_graph_output(value) {
                    continue;
                }
                let Some(rep_output) = rep.output else { continue };
                graph.replace_downstream_node_input(index, output, rep.node, rep_output);
                replaced = true;
            }
            if replaced {
                modified = true;
                if graph.check_output_edges(index, 0) {
                    graph.remove_node(index);
                }
            }
        }
        Ok(modified)
    }
}
