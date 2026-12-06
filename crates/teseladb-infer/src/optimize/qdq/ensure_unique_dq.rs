// Origin: 4ca6a744bff0d5266c039ee04e406a9d8aba0b08f8187c7cea53cfc7cd69f9f6
// Origin: f020b58dffbd2768b96b79349b6d035e8401b2759d82ca1ac2b73fb7183a1be4
//! One DQ node for each input a DQ node feeds, from the original's `EnsureUniqueDQForNodeUnit`.
//!
//! A node unit takes the DQ nodes of its inputs as its own, so a DQ node read by several inputs is copied, one copy for
//! each input, the original kept for the first. When the DQ node also writes a graph output or a subgraph reads it, the
//! original stays for those and every input of the graph gets a copy. Only the inputs of nodes of the same graph get
//! copies: node units do not cross into subgraphs.

use crate::model::Weight;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Edge, Editor};
use crate::optimize::node_unit::match_dq_node;
use crate::optimize::rule::{GraphTransformer, recurse};

/// Gives each input of a node read from a DQ node a DQ node of its own.
pub struct EnsureUniqueDqForNodeUnit;

const TRANSFORMER_NAME: &str = "EnsureUniqueDQForNodeUnit";

/// A copy of the DQ node of `edge` feeds the input of the edge, as the original's `DuplicateDQForOutputEdge`.
fn duplicate_dq_for_output_edge(graph: &mut Editor, edge: Edge) {
    let Some(dq) = graph.node(edge.src).cloned() else { return };
    let ty = graph.value(edge.value).and_then(|v| v.ty.clone());
    let base = format!("{}/duplicated", graph.value_name(edge.value));
    let value = graph.add_value(&base, ty);
    let mut copy = dq;
    copy.name = graph.generate_node_name(&format!("{}/duplicated", copy.name));
    copy.outputs = vec![Some(value)];
    graph.add_node(copy);
    graph.replace_node_input(edge.dst, edge.dst_input, value);
}

/// The copies of a DQ node, as the original's `EnsureUniqueDQForEachExplicitOutputEdge`; whether it made one.
fn ensure_unique_dq_for_each_explicit_output_edge(graph: &mut Editor, node: usize) -> bool {
    if !graph.node(node).is_some_and(match_dq_node) {
        return false;
    }
    let produces_graph_output = graph.node_produces_graph_output(node);
    let edges = graph.output_edges_of(node, 0);
    if edges.is_empty() || (edges.len() == 1 && !produces_graph_output) {
        return false;
    }
    let explicit = |e: &Edge| graph.node(e.dst).is_some_and(|n| e.dst_input < n.inputs.len());
    let (explicit_edges, implicit_edges): (Vec<Edge>, Vec<Edge>) =
        edges.into_iter().partition(|e| explicit(e));
    let preserve_original = produces_graph_output || !implicit_edges.is_empty();
    let skip = usize::from(!preserve_original && !explicit_edges.is_empty());
    let mut modified = false;
    for edge in explicit_edges.into_iter().skip(skip) {
        duplicate_dq_for_output_edge(graph, edge);
        modified = true;
    }
    modified
}

impl GraphTransformer for EnsureUniqueDqForNodeUnit {
    fn name(&self) -> &str {
        TRANSFORMER_NAME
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
            modified |= ensure_unique_dq_for_each_explicit_output_edge(graph, node);
        }
        Ok(modified)
    }
}
