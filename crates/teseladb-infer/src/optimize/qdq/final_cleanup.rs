// Origin: 6b16897c2cbaa133ef600fed80ea90209157a0e4fbebbf6467a21b7c4054c76c
// Origin: 338cb73d6cf65d2a172f5717eb59494b8a09d36d425adef34571667af3b00dae
//! The cleanup of Q and DQ nodes that undo each other, from the original's `QDQFinalCleanupTransformer`.
//!
//! After the fusions of the level, a DQ node followed only by Q nodes of its scale and zero point gives back the
//! values it read, and so does, within rounding, a Q node followed only by DQ nodes of its scale and zero point: both
//! go, and the readers of the last node read the input of the first. The second kind goes only when asked, since it
//! drops a rounding. When the last node wrote a graph output, the node before the pair writes it, or an Identity of the
//! input of the pair does.

use super::util::standard_version;
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::node_unit::{is_qdq_pair_supported, match_dq_node, match_q_node};
use crate::optimize::rule::{GraphTransformer, recurse};

/// Removes the DQ and Q pairs, and the Q and DQ pairs when asked, that undo each other.
pub struct QdqFinalCleanup {
    /// Also the Q and DQ pairs.
    pub enable_q_dq_cleanup: bool,
}

/// The kind of pair to remove.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeSequence {
    QDq,
    DqQ,
}

/// Whether a node is a Q, or a DQ.
type Matcher = fn(&Node) -> bool;

/// The nodes after `first` that the pair would remove, when every one of them can go.
fn second_nodes(
    graph: &Editor,
    weights: &[Weight<'_>],
    sequence: NodeSequence,
    first: usize,
) -> Option<Vec<usize>> {
    let (match_first, match_second): (Matcher, Matcher) = match sequence {
        NodeSequence::QDq => (match_q_node, match_dq_node),
        NodeSequence::DqQ => (match_dq_node, match_q_node),
    };
    let edges = graph.output_edges(first);
    if !graph.node(first).is_some_and(match_first)
        || edges.is_empty()
        || graph.node_produces_graph_output(first)
    {
        return None;
    }
    let mut seconds: Vec<usize> = edges.iter().map(|e| e.dst).collect();
    seconds.dedup();
    for &second in &seconds {
        let produces_graph_output = graph.node_produces_graph_output(second);
        let out_edges = graph.output_edges(second);
        let explicit = out_edges
            .iter()
            .all(|e| graph.node(e.dst).is_some_and(|n| e.dst_input < n.inputs.len()));
        if !graph.node(second).is_some_and(match_second)
            || !is_qdq_pair_supported(graph, weights, first, second, false)
            || (produces_graph_output && !out_edges.is_empty())
            || (!produces_graph_output && out_edges.len() != 1)
            || !explicit
        {
            return None;
        }
    }
    Some(seconds)
}

/// Removes a pair of `sequence` from `first`, as the original's `CleanUpNodeSequence`; whether it did.
fn clean_up_node_sequence(
    graph: &mut Editor,
    weights: &[Weight<'_>],
    sequence: NodeSequence,
    first: usize,
) -> bool {
    let Some(seconds) = second_nodes(graph, weights, sequence, first) else { return false };
    let Some(first_input) = graph.node(first).and_then(|n| n.inputs.first().copied().flatten())
    else {
        return false;
    };
    // The node before the pair may take over the graph output only when the pair alone reads its value and that
    // value is not a graph output itself.
    let source_alone =
        graph.consumers(first_input).len() == 1 && !graph.is_graph_output(first_input);
    let source = graph
        .input_edges(first)
        .first()
        .filter(|_| graph.input_edges(first).len() == 1 && source_alone)
        .copied();
    for &second in &seconds {
        if graph.node_produces_graph_output(second) {
            let Some(output) =
                graph.node(second).and_then(|n| n.outputs.first().copied().flatten())
            else {
                continue;
            };
            match source {
                Some(edge) if seconds.len() == 1 => {
                    // The node before the pair writes the graph output; what read its old output reads it too.
                    if let Some(src) = graph.node_mut(edge.src) {
                        src.outputs[edge.src_output] = Some(output);
                    }
                    for reader in graph.consumers(edge.value) {
                        if reader != first {
                            rename_input(graph, reader, edge.value, output);
                        }
                    }
                }
                _ => {
                    let name = graph.generate_node_name("QDQFinalCleanupTransformer");
                    let version = standard_version(graph);
                    graph.add_node(Node {
                        name,
                        domain: String::new(),
                        op_type: "Identity".to_string(),
                        overload: String::new(),
                        version,
                        inputs: vec![Some(first_input)],
                        outputs: vec![Some(output)],
                        attributes: Vec::new(),
                    });
                }
            }
        } else if let Some(edge) = graph.output_edges(second).first().copied() {
            graph.replace_node_input(edge.dst, edge.dst_input, first_input);
        }
        graph.remove_node(second);
    }
    graph.remove_node(first);
    true
}

/// Node `node` reads `new` where it read `old`.
fn rename_input(graph: &mut Editor, node: usize, old: u32, new: u32) {
    if let Some(n) = graph.node_mut(node) {
        for input in &mut n.inputs {
            if *input == Some(old) {
                *input = Some(new);
            }
        }
    }
}

impl GraphTransformer for QdqFinalCleanup {
    fn name(&self) -> &str {
        "QDQFinalCleanupTransformer"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for node in graph.topological_order() {
            if graph.node(node).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, node, level)?;
            modified |= clean_up_node_sequence(graph, weights, NodeSequence::DqQ, node);
            if self.enable_q_dq_cleanup {
                modified |= clean_up_node_sequence(graph, weights, NodeSequence::QDq, node);
            }
        }
        Ok(modified)
    }
}
