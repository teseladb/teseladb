// Origin: 3cdfb101e94ff216a634c9cf113438392d699d868033fa72d9128f5d4bd64ca1
// Origin: 5ade52c082965154953fa047b333699d4540ed3a8572de915065fce8f298c62f
//! The unsqueeze elimination (026 FR-126), from the original's: an Unsqueeze of a constant weight, with its axes in an
//! attribute, gives way to a copy of the weight with the new dimensions.

use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::{RewriteRule, RuleEffect};

/// Replaces an Unsqueeze of a constant weight with the weight reshaped.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnsqueezeElimination;

impl RewriteRule for UnsqueezeElimination {
    fn name(&self) -> &str {
        "UnsqueezeElimination"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Unsqueeze"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], _: usize, n: &Node) -> bool {
        graph.constant_value(n.inputs.first().copied().flatten()).is_some()
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let invalid = |message: String| OptimizeError::new("UnsqueezeElimination", &message);
        // The condition found the node and its constant input.
        let (n, input, tensor) = graph
            .node(node)
            .and_then(|n| {
                let input = n.inputs.first().copied().flatten();
                Some((n, input, graph.constant_value(input)?))
            })
            .ok_or(invalid("no constant input".into()))?;
        let input_name = input.map(|v| graph.value_name(v)).unwrap_or_default();
        let new_name = graph.generate_value_name(&format!("UnsqueezeElimination_{input_name}"));
        if !graph.can_replace_node_with_initializer(node, &new_name) {
            return Ok(RuleEffect::None);
        }
        let Some(mut axes) = n.attribute("axes").and_then(|a| a.as_ints()).map(<[i64]>::to_vec)
        else {
            return Ok(RuleEffect::None);
        };
        let label = n.label().to_string();
        let weight = weights.get(tensor as usize).ok_or(invalid("no weight".into()))?;
        let output_rank = i64::try_from(axes.len() + weight.dims.len()).unwrap_or(i64::MAX);
        for axis in &mut axes {
            if *axis < -output_rank || *axis >= output_rank {
                return Err(invalid(format!(
                    "'axes' has an out of range axis value {axis} for output rank {output_rank}. This is an invalid \
                     model. Node: {label}"
                )));
            }
            if *axis < 0 {
                *axis += output_rank;
            }
        }
        let mut new_dims: Vec<Option<usize>> = vec![None; axes.len() + weight.dims.len()];
        for &axis in &axes {
            let slot = &mut new_dims[usize::try_from(axis).unwrap_or(0)];
            if slot.is_some() {
                return Err(invalid(format!(
                    "'axes' has a duplicate axis value {axis}. This is an invalid model. Node: {label}"
                )));
            }
            *slot = Some(1);
        }
        let mut old = weight.dims.iter();
        let dims: Vec<usize> =
            new_dims.into_iter().map(|d| d.or_else(|| old.next().copied()).unwrap_or(1)).collect();
        let (dtype, data) = (weight.dtype, weight.data.to_vec());
        let value = graph.add_initializer(weights, &new_name, dtype, dims, data);
        graph.replace_node_with_initializer(node, value);
        Ok(RuleEffect::RemovedCurrentNode)
    }
}
