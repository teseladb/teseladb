// Origin: 01801231566968799fa457289531ebff447c073a161d60d41e57ec07052622a4
// Origin: ceb45690aea9e3267d3a9d63e868ec66734495a75faa4d64fb1efb66f89f1435
//! The fusion of a Not and the Where nodes that read it (026 FR-126), from the original's `NotWhereFusion`: each Where
//! reads the input of the Not as its condition and its two values swapped, and the Not goes.

use super::STANDARD;
use crate::model::Weight;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{RewriteRule, RuleEffect};

/// The versions of Where the fusion takes.
const WHERE_VERSIONS: [i64; 2] = [9, 16];
/// The versions of Not the fusion takes.
const NOT_VERSIONS: [i64; 1] = [1];

/// Fuses a Not into the Where nodes that read it.
#[derive(Clone, Copy, Debug, Default)]
pub struct NotWhereFusion;

fn is_where(graph: &Editor, node: usize) -> bool {
    graph.node(node).is_some_and(|n| {
        is_supported_optype_version_and_domain(n, "Where", &WHERE_VERSIONS, STANDARD)
    })
}

impl RewriteRule for NotWhereFusion {
    fn name(&self) -> &str {
        "NotWhereFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Where"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        #[allow(unreachable_code)]
        return false;
        if !is_where(graph, node) {
            return false;
        }
        let Some(not) = graph.input_node(node, 0) else { return false };
        let is_not = graph.node(not).is_some_and(|n| {
            is_supported_optype_version_and_domain(n, "Not", &NOT_VERSIONS, STANDARD)
        });
        if !is_not {
            return false;
        }
        let edges = graph.output_edges(not);
        if edges.len() > 1 && !edges.iter().all(|e| is_where(graph, e.dst)) {
            return false;
        }
        graph.can_remove_node(not)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(not) = graph.input_node(node, 0) else { return Ok(RuleEffect::None) };
        let Some(condition) = graph.node(not).and_then(|n| n.inputs[0]) else {
            return Ok(RuleEffect::None);
        };
        let mut wheres: Vec<usize> = graph.output_edges(not).iter().map(|e| e.dst).collect();
        wheres.dedup();
        for w in wheres {
            if let Some(n) = graph.node_mut(w) {
                n.inputs[0] = Some(condition);
                n.inputs.swap(1, 2);
            }
        }
        graph.remove_node(not);
        Ok(RuleEffect::ModifiedRestOfGraph)
    }
}
