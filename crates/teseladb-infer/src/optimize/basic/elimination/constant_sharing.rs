// Origin: 424ce7cf0dc66c34006a555d82bd4811e011353da1dafde386dd18f899b7599b
// Origin: b51d2d3d658d6c6101713507065556a7b3e98a306788d837864862ccb39833a0
//! The constant sharing (026 FR-126), from the original's: small constant weights of the same type, shape and bytes
//! become one, which every node that read one of them reads.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::Weight;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::GraphTransformer;
use crate::tensor::{DataType, Dim};

/// Most elements of a weight that is shared.
pub const TENSOR_ELEM_COUNT_THRESHOLD: usize = 8;

/// Shares equal small constant weights, but those of `excluded` names.
#[derive(Clone, Debug, Default)]
pub struct ConstantSharing {
    /// Weights that are never shared, by name.
    pub excluded: BTreeSet<String>,
}

/// The elements of a value of a known shape, when they are at most the threshold and at least one.
fn allowed_to_share(graph: &Editor, value: u32) -> Option<usize> {
    let shape = graph.value(value)?.ty.as_ref()?.shape.as_ref()?;
    let mut elements = 1usize;
    for d in shape.dims() {
        let Dim::Value(v) = d else { return None };
        elements = elements.checked_mul(*v)?;
        if elements > TENSOR_ELEM_COUNT_THRESHOLD {
            return None;
        }
    }
    (elements > 0).then_some(elements)
}

impl GraphTransformer for ConstantSharing {
    fn name(&self) -> &str {
        "ConstantSharing"
    }

    /// The original's build for inference runs it once a level.
    fn should_only_apply_once(&self) -> bool {
        true
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        _: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        // The constant weights (no graph input may replace them) that are no graph output, with their tensors.
        let candidates: Vec<(u32, &Weight<'_>)> = graph
            .initializers
            .iter()
            .map(|i| i.value)
            .filter(|&v| !graph.is_graph_output(v) && !self.excluded.contains(graph.value_name(v)))
            .filter_map(|v| {
                let tensor = graph.constant_initializer(graph.value_name(v), true)?;
                Some((v, weights.get(tensor as usize)?))
            })
            .collect();
        // The shared weight of each type, rank, element count and bytes.
        let mut shared: BTreeMap<(i32, usize, usize, Vec<usize>, Vec<u8>), u32> = BTreeMap::new();
        for (value, weight) in candidates {
            let Some(elements) = allowed_to_share(graph, value) else { continue };
            if !matches!(
                weight.dtype,
                DataType::F32 | DataType::F64 | DataType::I32 | DataType::I64
            ) {
                continue;
            }
            let consumers = graph.consumers(value);
            let from_subgraph =
                consumers.iter().any(|&c| graph.implicit_inputs(c).contains(&value));
            if from_subgraph || consumers.is_empty() {
                continue;
            }
            let rank = graph
                .value(value)
                .and_then(|v| v.ty.as_ref())
                .and_then(|t| t.shape.as_ref())
                .map_or(0, crate::tensor::SymbolicShape::rank);
            let key = (
                weight.dtype.format_code(),
                rank,
                elements,
                weight.dims.clone(),
                weight.data.to_vec(),
            );
            match shared.get(&key) {
                None => {
                    shared.insert(key, value);
                }
                Some(&target) => {
                    for c in consumers {
                        // A consumer is a node of the graph.
                        let inputs = graph.node_mut(c).map(|n| &mut n.inputs);
                        for input in inputs.into_iter().flatten() {
                            if *input == Some(value) {
                                *input = Some(target);
                            }
                        }
                    }
                    modified = true;
                }
            }
        }
        Ok(modified)
    }
}
