// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! The order of the nodes of a graph (026 FR-090, FR-119), from the original graph's topological sort.
//!
//! A node goes after the nodes that write its inputs and after those that write a value one of its subgraphs reads
//! from outside (the original's implicit inputs). Among the nodes ready at a time, the first in the file goes first,
//! so a file already in order keeps its order. A cycle leaves nodes that never get ready, and the first of them is
//! named in the error.

use std::collections::{BTreeMap, BTreeSet};

use super::proto::{Graph, Node};
use super::{OnnxError, node_label};

/// The names a subgraph reads from the graphs that hold it: what its nodes and outputs read and it does not write.
pub(crate) fn outer_reads<'a>(graph: &Graph<'a>) -> BTreeSet<&'a str> {
    let mut defined: BTreeSet<&str> = graph.inputs.iter().map(|v| v.name).collect();
    defined.extend(graph.initializers.iter().map(|t| t.name));
    defined.extend(graph.nodes.iter().flat_map(|n| n.outputs.iter().copied()));
    let mut reads = BTreeSet::new();
    for node in &graph.nodes {
        reads.extend(node_reads(node));
    }
    reads.extend(graph.outputs.iter().map(|v| v.name));
    reads.retain(|n| !n.is_empty() && !defined.contains(n));
    reads
}

/// What a node reads: its inputs and what its subgraphs read from outside.
pub(crate) fn node_reads<'a>(node: &Node<'a>) -> BTreeSet<&'a str> {
    let mut reads: BTreeSet<&str> = node.inputs.iter().copied().filter(|n| !n.is_empty()).collect();
    for g in node.subgraphs() {
        reads.extend(outer_reads(g));
    }
    reads
}

/// The indices of the nodes of `graph` in an order where each node goes after the nodes it reads from.
///
/// # Errors
///
/// [`OnnxError::Cycle`] when the nodes depend on each other in a cycle.
pub fn topological_order(graph: &Graph<'_>) -> Result<Vec<usize>, OnnxError> {
    let mut producer: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, node) in graph.nodes.iter().enumerate() {
        for &out in &node.outputs {
            if !out.is_empty() {
                producer.entry(out).or_insert(i);
            }
        }
    }
    let n = graph.nodes.len();
    let mut consumers: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut pending = vec![0usize; n];
    for (i, node) in graph.nodes.iter().enumerate() {
        let sources: BTreeSet<usize> =
            node_reads(node).into_iter().filter_map(|name| producer.get(name).copied()).collect();
        for p in sources {
            consumers[p].push(i);
            pending[i] += 1;
        }
    }
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| pending[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(i) = ready.pop_first() {
        order.push(i);
        for &c in &consumers[i] {
            pending[c] -= 1;
            if pending[c] == 0 {
                ready.insert(c);
            }
        }
    }
    if order.len() < n {
        let stuck = (0..n).find(|&i| pending[i] > 0).unwrap_or(0);
        return Err(OnnxError::Cycle { node: node_label(&graph.nodes[stuck]) });
    }
    Ok(order)
}
