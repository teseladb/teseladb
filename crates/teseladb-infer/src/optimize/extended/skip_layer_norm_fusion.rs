// Origin: 8e334584bdaa5092215c51aba676e2b01d0d807a12e1daf91faa611e8010405f
// Origin: 3dc32fb1577bc1aa6e4c2c42d537d60463c0e68069b0fffef1860b29e26b8448
//! The fusion of an `Add` and the `LayerNormalization` that reads it into one `SkipLayerNormalization` node of the
//! original's own domain, with a second `Add` of a constant bias when there is one (026 FR-126), from the original's
//! `SkipLayerNormFusion`.
//!
//! ```text
//! Format 1:                  Format 2:                  Format 3:
//!   [Sub1]  C    [Sub2]        [Sub1] [Sub2]  C           [Sub1]   [Sub2]
//!       \  /     /                \      \   /               \       /
//!       Add2    /                  \     Add2                 \     /
//!          \   /                    \    /                     \   /
//!           Add1                     Add1                       Add1
//!            |                        |                          |
//!    LayerNormalization       LayerNormalization         LayerNormalization
//! ```
//!
//! The original inserts a `Cast` to single precision before each input of another type than the output: the importer
//! loads half precision in single precision, so every input the fusion takes is of single precision already.

use super::utils::{input_at, new_node, output_edges_count, value_dims, value_dtype};
use crate::model::{AttrValue, Attribute, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{EdgeEndToMatch, Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim};

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The element types the layer normalization takes; half precision reaches the optimizers in single precision.
const SUPPORTED_TYPES: [DataType; 1] = [DataType::F32];
/// The epsilon of a fused node whose `LayerNormalization` has none, the original's `kDefaultSkipLayerNormEpsilon`.
pub const DEFAULT_SKIP_LAYER_NORM_EPSILON: f32 = 1e-12;
const ADD_VERSIONS: &[i64] = &[7, 13, 14];
/// The rank of the inputs of the first `Add`.
const INPUT_RANK: usize = 3;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct SkipLayerNormFusion;

/// Whether every input of a node is of a supported type, as the original's `IsSupportedDataType`.
fn is_supported_data_type(graph: &Editor, node: usize) -> bool {
    graph.node(node).is_some_and(|n| {
        n.inputs
            .iter()
            .all(|&v| value_dtype(graph, v).is_some_and(|t| SUPPORTED_TYPES.contains(&t)))
    })
}

/// Whether two sizes are the same fixed size or the same named one.
fn same_dim(a: &Dim, b: &Dim) -> bool {
    match (a, b) {
        (Dim::Value(x), Dim::Value(y)) => x == y,
        (Dim::Param(x), Dim::Param(y)) => x == y,
        _ => false,
    }
}

/// The first `Add`: one reader, and two inputs of three dimensions of the same sizes.
fn check_first_add(graph: &Editor, add: usize) -> bool {
    if !is_supported_data_type(graph, add) || output_edges_count(graph, add) != 1 {
        return false;
    }
    let (Some(a), Some(b)) =
        (value_dims(graph, input_at(graph, add, 0)), value_dims(graph, input_at(graph, add, 1)))
    else {
        return false;
    };
    a.len() == INPUT_RANK && b.len() == INPUT_RANK && a.iter().zip(&b).all(|(x, y)| same_dim(x, y))
}

/// The second `Add`: one reader, an input of three dimensions and a constant of one whose size is the last of the
/// other.
fn check_second_add(graph: &Editor, add: usize) -> bool {
    if !is_supported_data_type(graph, add) || output_edges_count(graph, add) != 1 {
        return false;
    }
    let bias = input_at(graph, add, 1);
    if graph.constant_value(bias).is_none() {
        return false;
    }
    let (Some(a), Some(b)) = (value_dims(graph, input_at(graph, add, 0)), value_dims(graph, bias))
    else {
        return false;
    };
    match (a.as_slice(), b.as_slice()) {
        ([_, _, Dim::Value(x)], [Dim::Value(y)]) => x == y,
        _ => false,
    }
}

/// The step from a node up to the `Add` that writes its input `input`.
const fn add_step(input: usize) -> EdgeEndToMatch {
    EdgeEndToMatch {
        src_arg_index: 0,
        dst_arg_index: input,
        op_type: "Add",
        versions: ADD_VERSIONS,
        domain: DOMAIN,
    }
}

/// The format matched above a `LayerNormalization`: the first `Add`, and the second one of formats 1 and 2.
enum Format {
    One { add1: usize, add2: usize },
    Two { add1: usize, add2: usize },
    Three { add1: usize },
}

fn match_format(graph: &Editor, ln: usize) -> Option<Format> {
    let free = |n: usize| !graph.node_produces_graph_output(n);
    let two_adds = |second_input: usize| {
        let path = graph.find_path(ln, true, &[add_step(0), add_step(second_input)])?;
        let (add1, add2) = (path[0], path[1]);
        (check_first_add(graph, add1) && check_second_add(graph, add2) && free(add1) && free(add2))
            .then_some((add1, add2))
    };
    if let Some((add1, add2)) = two_adds(0) {
        return Some(Format::One { add1, add2 });
    }
    if let Some((add1, add2)) = two_adds(1) {
        return Some(Format::Two { add1, add2 });
    }
    let path = graph.find_path(ln, true, &[add_step(0)])?;
    let add1 = path[0];
    (check_first_add(graph, add1) && free(add1)).then_some(Format::Three { add1 })
}

/// Whether a value has a known shape of other than one dimension.
fn not_one_dimension(graph: &Editor, value: Option<u32>) -> bool {
    value_dims(graph, value).is_some_and(|d| d.len() != 1)
}

impl GraphTransformer for SkipLayerNormFusion {
    fn name(&self) -> &str {
        "SkipLayerNormFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for ln in graph.topological_order() {
            if graph.node(ln).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, ln, level)?;
            let is_ln = graph.node(ln).is_some_and(|n| {
                is_supported_optype_version_and_domain(n, "LayerNormalization", &[1, 17], DOMAIN)
            });
            if !is_ln || !is_supported_data_type(graph, ln) {
                continue;
            }
            let Some(format) = match_format(graph, ln) else { continue };
            // The fused node takes gamma and beta of one dimension.
            let Some(ln_node) = graph.node(ln) else { continue };
            let gamma = input_at(graph, ln, 1);
            let beta = ln_node.inputs.get(2).copied().flatten();
            if not_one_dimension(graph, gamma)
                || (ln_node.inputs.len() > 2 && not_one_dimension(graph, beta))
            {
                continue;
            }
            let epsilon = match ln_node.attribute("epsilon").map(|a| &a.value) {
                Some(AttrValue::Float(e)) => *e,
                _ => DEFAULT_SKIP_LAYER_NORM_EPSILON,
            };
            let outputs = ln_node.outputs.clone();
            let add1 = match format {
                Format::One { add1, .. } | Format::Two { add1, .. } | Format::Three { add1 } => {
                    add1
                }
            };
            let mut inputs = vec![input_at(graph, add1, 0), input_at(graph, add1, 1), gamma, beta];
            let mut remove = vec![add1, ln];
            match format {
                Format::One { add2, .. } => {
                    inputs[0] = input_at(graph, add2, 0);
                    inputs.push(input_at(graph, add2, 1));
                    remove.push(add2);
                }
                Format::Two { add2, .. } => {
                    inputs[1] = input_at(graph, add2, 0);
                    inputs.push(input_at(graph, add2, 1));
                    remove.push(add2);
                }
                Format::Three { .. } => {}
            }
            // The fused node writes the outputs of the normalization: the sums may have no other reader.
            if !graph.reads_stay_inside(&remove, &outputs) {
                continue;
            }
            for n in remove {
                graph.remove_node(n);
            }
            let name = graph.generate_node_name("SkipLayerNormalization");
            let mut node = new_node(name, CONTRIB, CONTRIB_OPSET, "SkipLayerNormalization", inputs);
            node.attributes
                .push(Attribute { name: "epsilon".to_string(), value: AttrValue::Float(epsilon) });
            node.outputs = outputs;
            graph.add_node(node);
            modified = true;
        }
        Ok(modified)
    }
}
