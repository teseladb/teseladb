// Origin: ccc8a5d42c4024ddec206b9ba7bb79cc9c7fbab98b8d39ca56a9b55407ecf574
// Origin: bf9646e5a43b324d2dd4f74991dfdd434e3a8b9122676f5096b1b3558cfa77f3
// Origin: 7cb1e64a60066916071a7e0998689f774c7de6853e8b02bc2d39b5ef1a080dd4
//! The selectors of Q/DQ groups (026 FR-126), from the original's `qdq_selectors`.
//!
//! A [`NodeGroupSelector`] looks at a node with the DQ nodes that feed it and the Q nodes that read it and says whether
//! they make a group an operator of quantized values can take: how many DQ and Q nodes, which types, which scales.
//! [`get_qdq_selection`] finds those nodes, and a redundant Clip or Relu between the node and its Q, and asks the
//! selector. [`BaseSelector`] turns the group into the [`NodesToOptimize`] of an action.
//!
//! The original's selectors also take flags for 4-bit types; the executor has no 4-bit type (they are out of
//! `import/runtime-ops.tsv`), so a value of one never reaches a selector and those flags have nothing to check. The
//! selector of a DQ before a MatMul that becomes a MatMulNBits is out with that operator (`import/runtime-files.tsv`).

use super::util::{constant_input, q_type_without_zero_point, value_dtype};
use crate::model::{Attribute, Node, Weight};
use crate::optimize::extended::utils::clip_constant_min_max;
use crate::optimize::graph_edit::{Editor, weight_f64s};
use crate::optimize::node_unit::{
    DQ_OP_NAME, NodeGroup, Q_OP_NAME, SCALE_ID, ZERO_POINT_ID, is_dq_supported,
    is_q_or_dq_scale_positive_constant_scalar, is_qdq_pair_supported,
};
use crate::optimize::selector_action::{NodeSelector, NodesToOptimize};
use crate::tensor::{DataType, Dim};

/// Checks whether a node, its DQ nodes, a redundant Clip and its Q nodes make a group.
pub trait NodeGroupSelector {
    /// Whether they make a group.
    fn check(&self, s: &Selection<'_, '_>) -> bool;
}

/// What a selector looks at: the graph and its weights, the node, the redundant Clip, the DQ nodes that feed the node
/// and the Q nodes that read it (or the Clip).
pub struct Selection<'g, 'w> {
    /// The graph.
    pub graph: &'g Editor,
    /// Its weights.
    pub weights: &'w [Weight<'w>],
    /// The node.
    pub node: usize,
    /// A Clip or Relu the Q after it makes redundant.
    pub clip: Option<usize>,
    /// The DQ nodes, by input.
    pub dq: Vec<usize>,
    /// The Q nodes, by output.
    pub q: Vec<usize>,
}

/// Whether a type has 16 bits.
pub(super) fn is_16bit(dtype: Option<DataType>) -> bool {
    matches!(dtype, Some(DataType::I16 | DataType::U16))
}

impl Selection<'_, '_> {
    /// The type of the value DQ node `k` reads; `None` without one, as for a node of fewer inputs than its operator
    /// has.
    pub(super) fn dq_type(&self, k: usize) -> Option<DataType> {
        let node = self.graph.node(*self.dq.get(k)?)?;
        value_dtype(self.graph, node.inputs.first().copied().flatten())
    }

    /// The type of the value Q node `k` writes.
    pub(super) fn q_type(&self, k: usize) -> Option<DataType> {
        let node = self.graph.node(self.q[k])?;
        value_dtype(self.graph, node.outputs.first().copied().flatten())
    }

    fn actual_values(&self, input: bool) -> usize {
        self.graph.node(self.node).map_or(0, |n| {
            let defs = if input { &n.inputs } else { &n.outputs };
            defs.iter().flatten().count()
        })
    }

    fn can_create_group(&self, clip: Option<usize>) -> bool {
        let group = NodeGroup {
            dq_nodes: self.dq.clone(),
            q_nodes: self.q.clone(),
            target: self.node,
            redundant_clip: clip,
        };
        group.can_create(self.graph).is_ok()
    }

    /// The base check, as the original's `CheckQDQNodes`: `num_dq_inputs` DQ nodes (by default one per input the node
    /// has), a valid group, and, unless no Q node is allowed, one Q node per output that alone reads it and no graph
    /// output written by the node.
    pub(super) fn check_qdq_nodes(
        &self,
        num_dq_inputs: Option<usize>,
        empty_q_allowed: bool,
    ) -> bool {
        let num_dq_inputs = num_dq_inputs.unwrap_or_else(|| self.actual_values(true));
        if num_dq_inputs != self.dq.len() || !self.can_create_group(self.clip) {
            return false;
        }
        if self.q.is_empty() {
            return empty_q_allowed;
        }
        self.actual_values(false) == self.q.len()
            && self.q.len() == self.graph.output_edges(self.node).len()
            && !self.graph.node_produces_graph_output(self.node)
    }

    /// A valid group of one DQ node and no redundant Clip, as `DropDQ` and `TopK` check it.
    pub(super) fn single_dq_group(&self) -> bool {
        self.clip.is_none() && self.dq.len() == 1 && self.can_create_group(None)
    }

    /// Whether the scales and zero points of Q node `q` and DQ node `dq` are equal constant scalars.
    pub(super) fn pair_supported(&self, q: usize, dq: usize) -> bool {
        is_qdq_pair_supported(self.graph, self.weights, q, dq, true)
    }
}

/// The nodes of an operator that feed node `node`, by input, as the original's `FindParentsByType`.
fn find_parents_by_type(graph: &Editor, node: usize, op: &str) -> Vec<usize> {
    let count = graph.node(node).map_or(0, |n| n.inputs.len());
    let mut parents = vec![None; count];
    // An edge into the node is at one of its inputs.
    for e in graph.input_edges(node) {
        if graph.node(e.src).is_some_and(|n| n.op_type == op) {
            parents[e.dst_input] = Some(e.src);
        }
    }
    parents.into_iter().flatten().collect()
}

/// The nodes of an operator that read node `node`, by output, as the original's `FindChildrenByType`.
fn find_children_by_type(graph: &Editor, node: usize, op: &str) -> Vec<usize> {
    let count = graph.node(node).map_or(0, |n| n.outputs.len());
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); count];
    for e in graph.output_edges(node) {
        if graph.node(e.dst).is_some_and(|n| n.op_type == op) {
            children[e.src_output].push(e.dst);
        }
    }
    children.into_iter().flatten().collect()
}

/// The lowest and highest value of a type of quantization, as the original's `GetDataTypeMinMax`.
fn data_type_min_max(dtype: DataType) -> Option<(i32, i32)> {
    match dtype {
        DataType::I8 => Some((i32::from(i8::MIN), i32::from(i8::MAX))),
        DataType::U8 => Some((i32::from(u8::MIN), i32::from(u8::MAX))),
        DataType::I16 => Some((i32::from(i16::MIN), i32::from(i16::MAX))),
        DataType::U16 => Some((i32::from(u16::MIN), i32::from(u16::MAX))),
        _ => None,
    }
}

/// The constant scalar scale of a Q node, its zero point and the type it quantizes to, as the original's
/// `GetQScalarScaleZp`.
fn q_scalar_scale_zp(
    graph: &Editor,
    weights: &[Weight<'_>],
    q: usize,
) -> Option<(f32, i32, DataType)> {
    let node = graph.node(q)?;
    let scale = constant_input(graph, weights, node, SCALE_ID)?;
    if !scale.dims.is_empty() || scale.dtype != DataType::F32 {
        return None;
    }
    let scale = *weight_f64s(scale).first()? as f32;
    if node.inputs.get(ZERO_POINT_ID).copied().flatten().is_none() {
        return Some((scale, 0, q_type_without_zero_point(node)?));
    }
    let zp = constant_input(graph, weights, node, ZERO_POINT_ID)?;
    if !zp.dims.is_empty() {
        return None;
    }
    data_type_min_max(zp.dtype)?;
    let value = *weight_f64s(zp).first()? as i32;
    Some((scale, value, zp.dtype))
}

/// Whether the Q node `q` makes the Clip or Relu `clip` before it redundant, as the original's
/// `IsClipMadeRedundantByQ`: a Relu when the zero point is the lowest value of the type, a Clip when its range,
/// quantized, covers that of the type. A bound out of the range of `i32` saturates, where the original's conversion
/// has no defined value.
pub fn is_clip_made_redundant_by_q(
    graph: &Editor,
    weights: &[Weight<'_>],
    clip: usize,
    q: usize,
) -> bool {
    let Some((scale, zp, dtype)) = q_scalar_scale_zp(graph, weights, q) else { return false };
    let Some((min, max)) = data_type_min_max(dtype) else { return false };
    let Some(clip_node) = graph.node(clip) else { return false };
    match clip_node.op_type.as_str() {
        "Relu" => zp == min,
        "Clip" => {
            let Some((clip_min, clip_max)) = clip_constant_min_max(graph, weights, clip) else {
                return false;
            };
            let q_min = ((clip_min / scale).round_ties_even() as i32).saturating_add(zp);
            let q_max = ((clip_max / scale).round_ties_even() as i32).saturating_add(zp);
            q_min <= min && q_max >= max
        }
        _ => false,
    }
}

/// The Q/DQ group of node `node` that `selector` takes, as the original's `GetQDQSelection`. A Clip or Relu that alone
/// reads the node, that a Q alone reads and that the Q makes redundant is part of the group.
#[must_use]
pub fn get_qdq_selection(
    selector: &dyn NodeGroupSelector,
    graph: &Editor,
    weights: &[Weight<'_>],
    node: usize,
) -> Option<NodeGroup> {
    let dq = find_parents_by_type(graph, node, DQ_OP_NAME);
    let edges = graph.output_edges(node);
    let clip = match edges.as_slice() {
        [edge] => graph
            .node(edge.dst)
            .filter(|n| n.op_type == "Relu" || n.op_type == "Clip")
            .filter(|_| {
                graph.output_edges(edge.dst).len() == 1
                    && !graph.node_produces_graph_output(edge.dst)
            })
            .map(|_| edge.dst),
        _ => None,
    };
    let q = find_children_by_type(graph, clip.unwrap_or(node), Q_OP_NAME);
    if let Some(clip) = clip
        && (q.len() != 1 || !is_clip_made_redundant_by_q(graph, weights, clip, q[0]))
    {
        return None;
    }
    let selection = Selection { graph, weights, node, clip, dq, q };
    if !selector.check(&selection) {
        return None;
    }
    Some(NodeGroup {
        dq_nodes: selection.dq,
        q_nodes: selection.q,
        target: node,
        redundant_clip: clip,
    })
}

/// A DQ, a node that does not change the data, and a Q, with equal constant scalar scales and zero points.
#[derive(Clone, Copy, Debug)]
pub struct DropQdqNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
    /// A scale that is not positive too.
    pub allow_nonpositive_scale: bool,
}

impl Default for DropQdqNodeGroupSelector {
    fn default() -> DropQdqNodeGroupSelector {
        DropQdqNodeGroupSelector { allow_16bit: true, allow_nonpositive_scale: true }
    }
}

/// Whether a node keeps the values it reads: any node but a Resize, and a Resize of mode `nearest` and no coordinate
/// mode `tf_crop_and_resize`.
fn copies_values(n: &Node) -> bool {
    if n.op_type != "Resize" {
        return true;
    }
    let text = |name: &str| n.attribute(name).and_then(Attribute::as_string);
    !text("mode").is_some_and(|m| m != b"nearest")
        && text("coordinate_transformation_mode") != Some(b"tf_crop_and_resize".as_slice())
}

impl NodeGroupSelector for DropQdqNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if s.clip.is_some() || !s.check_qdq_nodes(Some(1), false) {
            return false;
        }
        let input = s.dq_type(0);
        if input != s.q_type(0) || (!self.allow_16bit && is_16bit(input)) {
            return false;
        }
        if !s.graph.node(s.node).is_some_and(copies_values) {
            return false;
        }
        if !self.allow_nonpositive_scale
            && !is_q_or_dq_scale_positive_constant_scalar(s.graph, s.weights, s.q[0])
        {
            return false;
        }
        s.pair_supported(s.q[0], s.dq[0])
    }
}

/// A DQ and a node.
#[derive(Clone, Copy, Debug)]
pub struct DropDqNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for DropDqNodeGroupSelector {
    fn default() -> DropDqNodeGroupSelector {
        DropDqNodeGroupSelector { allow_16bit: true }
    }
}

impl NodeGroupSelector for DropDqNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !s.single_dq_group() || (!self.allow_16bit && is_16bit(s.dq_type(0))) {
            return false;
        }
        is_dq_supported(s.graph, s.dq[0])
    }
}

/// A DQ, a node of one input, and a Q of the same type.
#[derive(Clone, Copy, Debug)]
pub struct UnaryNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for UnaryNodeGroupSelector {
    fn default() -> UnaryNodeGroupSelector {
        UnaryNodeGroupSelector { allow_16bit: true }
    }
}

impl NodeGroupSelector for UnaryNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !s.check_qdq_nodes(Some(1), false) {
            return false;
        }
        let input = s.dq_type(0);
        input == s.q_type(0) && (self.allow_16bit || !is_16bit(input))
    }
}

/// Two DQ nodes, a node, and a Q, all of one type.
#[derive(Clone, Copy, Debug)]
pub struct BinaryNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for BinaryNodeGroupSelector {
    fn default() -> BinaryNodeGroupSelector {
        BinaryNodeGroupSelector { allow_16bit: true }
    }
}

impl NodeGroupSelector for BinaryNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !s.check_qdq_nodes(None, false) {
            return false;
        }
        let input = s.dq_type(0);
        input == s.dq_type(1) && input == s.q_type(0) && (self.allow_16bit || !is_16bit(input))
    }
}

/// Any number of DQ nodes, a node, and Q nodes, all of one type.
#[derive(Clone, Copy, Debug)]
pub struct VariadicNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for VariadicNodeGroupSelector {
    fn default() -> VariadicNodeGroupSelector {
        VariadicNodeGroupSelector { allow_16bit: true }
    }
}

impl NodeGroupSelector for VariadicNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !s.check_qdq_nodes(None, false) {
            return false;
        }
        let input = s.dq_type(0);
        (1..s.dq.len()).all(|k| s.dq_type(k) == input)
            && (0..s.q.len()).all(|k| s.q_type(k) == input)
            && (self.allow_16bit || !is_16bit(input))
    }
}

/// A DQ, a Split, and Q nodes of the type of the DQ; optionally with the scale and zero point of the DQ.
#[derive(Clone, Copy, Debug, Default)]
pub struct SplitNodeGroupSelector {
    /// Each Q has the constant scalar scale and zero point of the DQ, so that the Q and DQ nodes can go.
    pub req_equal_quant_params: bool,
}

impl NodeGroupSelector for SplitNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if s.clip.is_some() || !s.check_qdq_nodes(Some(1), false) {
            return false;
        }
        let input = s.dq_type(0);
        (0..s.q.len()).all(|k| {
            s.q_type(k) == input
                && (!self.req_equal_quant_params || s.pair_supported(s.q[k], s.dq[0]))
        })
    }
}

/// The `f32` values of a constant scale input of a node, with the number of its dimensions.
fn constant_scales(s: &Selection<'_, '_>, node: usize) -> Option<(Vec<f32>, Vec<usize>)> {
    let n = s.graph.node(node)?;
    let weight = constant_input(s.graph, s.weights, n, SCALE_ID)?;
    if weight.dtype != DataType::F32 {
        return None;
    }
    Some((weight_f64s(weight).iter().map(|&v| v as f32).collect(), weight.dims.clone()))
}

/// Whether the scale of the bias of a Conv is that of its input times that of its weight, per output channel, as the
/// original's `CheckConvBiasScale`.
fn check_conv_bias_scale(s: &Selection<'_, '_>) -> bool {
    const ATOL: f32 = 1e-6;
    const RTOL: f32 = 1e-2;
    let (Some((x, x_dims)), Some((w, _)), Some((b, _))) =
        (constant_scales(s, s.dq[0]), constant_scales(s, s.dq[1]), constant_scales(s, s.dq[2]))
    else {
        return false;
    };
    if !(x_dims.is_empty() || x_dims == [1]) || x.is_empty() || w.is_empty() || b.is_empty() {
        return false;
    }
    if w.len() != 1 && b.len() != 1 && w.len() != b.len() {
        return false;
    }
    let x = x[0];
    if !x.is_finite() {
        return false;
    }
    (0..w.len().max(b.len())).all(|i| {
        let w = if w.len() == 1 { w[0] } else { w[i] };
        let b = if b.len() == 1 { b[0] } else { b[i] };
        let expected = x * w;
        w.is_finite() && b.is_finite() && (b - expected).abs() <= ATOL + RTOL * expected.abs()
    })
}

/// Whether the zero point of the bias of a Conv is missing or a constant `i32` of zeros, as the original's
/// `CheckConvBiasZeroPoint`.
fn check_conv_bias_zero_point(s: &Selection<'_, '_>) -> bool {
    // The bias's DequantizeLinear, when it has a zero point.
    let Some(node) =
        s.graph.node(s.dq[2]).filter(|n| n.inputs.get(ZERO_POINT_ID).copied().flatten().is_some())
    else {
        return true;
    };
    let Some(zp) = constant_input(s.graph, s.weights, node, ZERO_POINT_ID) else { return false };
    if zp.dtype != DataType::I32 {
        return false;
    }
    let values = weight_f64s(zp);
    !values.is_empty() && values.iter().all(|&v| v == 0.0)
}

/// DQ nodes of the input, the weight and the optional bias, a Conv or ConvTranspose, and a Q.
#[derive(Clone, Copy, Debug)]
pub struct ConvNodeGroupSelector {
    /// A signed 8-bit input, with a weight of its type.
    pub int8_allowed: bool,
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for ConvNodeGroupSelector {
    fn default() -> ConvNodeGroupSelector {
        ConvNodeGroupSelector { int8_allowed: true, allow_16bit: true }
    }
}

impl NodeGroupSelector for ConvNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        // The input and the weight at least: a node of fewer inputs is malformed.
        if s.dq.len() < 2 || !s.check_qdq_nodes(None, false) {
            return false;
        }
        let (input, weight) = (s.dq_type(0), s.dq_type(1));
        if input != s.q_type(0) {
            return false;
        }
        if input == Some(DataType::I8) && (!self.int8_allowed || weight != input) {
            return false;
        }
        if s.dq.len() == 3
            && (s.dq_type(2) != Some(DataType::I32)
                || !check_conv_bias_scale(s)
                || !check_conv_bias_zero_point(s))
        {
            return false;
        }
        self.allow_16bit || !(is_16bit(input) || is_16bit(weight))
    }
}

/// Two DQ nodes, a MatMul, and a Q for a QLinearMatMul, or no Q for a MatMulIntegerToFloat.
#[derive(Clone, Copy, Debug)]
pub struct MatMulNodeGroupSelector {
    /// A signed 8-bit input, with a weight of its type.
    pub int8_allowed: bool,
    /// No Q: a MatMulIntegerToFloat.
    pub matmulintegertofloat_allowed: bool,
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for MatMulNodeGroupSelector {
    fn default() -> MatMulNodeGroupSelector {
        MatMulNodeGroupSelector {
            int8_allowed: true,
            matmulintegertofloat_allowed: false,
            allow_16bit: true,
        }
    }
}

impl NodeGroupSelector for MatMulNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if s.dq.len() != 2 {
            return false;
        }
        let (input, weight) = (s.dq_type(0), s.dq_type(1));
        if input == Some(DataType::I8) && (!self.int8_allowed || weight != input) {
            return false;
        }
        if !self.allow_16bit && (is_16bit(input) || is_16bit(weight)) {
            return false;
        }
        if s.q.is_empty() {
            return self.matmulintegertofloat_allowed;
        }
        s.check_qdq_nodes(None, false) && input == s.q_type(0)
    }
}

/// Whether a value is missing, a scalar, or of one dimension of size 1 (or `expected_n`), as the original's
/// `IsScalarOr1DWithSizeOneOrN`. A value of unknown shape fails.
fn is_scalar_or_1d_with_size_one_or_n(
    graph: &Editor,
    value: Option<u32>,
    expected_n: Option<usize>,
) -> bool {
    let Some(value) = value else { return true };
    let Some(shape) = graph.value(value).and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.as_ref())
    else {
        return false;
    };
    match shape.dims() {
        [] => true,
        [Dim::Value(d)] => *d == 1 || expected_n == Some(*d),
        _ => false,
    }
}

/// The shape of a value, when it is known.
fn value_dims(graph: &Editor, value: Option<u32>) -> Option<&[Dim]> {
    graph.value(value?)?.ty.as_ref()?.shape.as_ref().map(|s| s.dims())
}

/// DQ nodes of A, B and an optional bias, a Gemm, and an optional Q.
#[derive(Clone, Copy, Debug)]
pub struct GemmNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for GemmNodeGroupSelector {
    fn default() -> GemmNodeGroupSelector {
        GemmNodeGroupSelector { allow_16bit: true }
    }
}

impl GemmNodeGroupSelector {
    /// The scales and zero points of A, B and Y are scalars or vectors QGemm takes.
    fn quant_params_fit(s: &Selection<'_, '_>) -> bool {
        let input = |node: usize, k: usize| {
            s.graph.node(node).and_then(|n| n.inputs.get(k).copied().flatten())
        };
        let [a, b, ..] = s.dq[..] else { return false };
        if input(a, ZERO_POINT_ID).is_none() || input(b, ZERO_POINT_ID).is_none() {
            return false;
        }
        let fits = |v, n| is_scalar_or_1d_with_size_one_or_n(s.graph, v, n);
        if !fits(input(a, SCALE_ID), None) || !fits(input(a, ZERO_POINT_ID), None) {
            return false;
        }
        let trans_b = s
            .graph
            .node(s.node)
            .and_then(|n| n.attribute("transB"))
            .and_then(Attribute::as_int)
            .is_some_and(|t| t != 0);
        let expected_n = match value_dims(s.graph, input(b, 0)) {
            Some([d0, d1]) => match if trans_b { d0 } else { d1 } {
                Dim::Value(n) => Some(*n),
                _ => None,
            },
            _ => None,
        };
        if !fits(input(b, SCALE_ID), expected_n) || !fits(input(b, ZERO_POINT_ID), expected_n) {
            return false;
        }
        let scale = value_dims(s.graph, input(b, SCALE_ID));
        let zp = value_dims(s.graph, input(b, ZERO_POINT_ID));
        match (scale, zp) {
            (Some(scale), Some(zp)) => {
                scale.len() == zp.len() && (scale.len() != 1 || scale[0] == zp[0])
            }
            _ => true,
        }
    }
}

impl NodeGroupSelector for GemmNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !s.check_qdq_nodes(None, true) || !GemmNodeGroupSelector::quant_params_fit(s) {
            return false;
        }
        let (a, b) = (s.dq_type(0), s.dq_type(1));
        if a == Some(DataType::I8) && a != b {
            return false;
        }
        if let Some(qn) = s.q.first().and_then(|&q| s.graph.node(q)) {
            if a != s.q_type(0) {
                return false;
            }
            let y = |k: usize| qn.inputs.get(k).copied().flatten();
            if !is_scalar_or_1d_with_size_one_or_n(s.graph, y(SCALE_ID), None)
                || (qn.inputs.len() > 2
                    && !is_scalar_or_1d_with_size_one_or_n(s.graph, y(ZERO_POINT_ID), None))
            {
                return false;
            }
        }
        if !self.allow_16bit && (is_16bit(a) || is_16bit(b)) {
            return false;
        }
        if s.dq.len() < 3 {
            return true;
        }
        let float = |name: &str| {
            s.graph.node(s.node).and_then(|n| n.attribute(name)).and_then(Attribute::as_float)
        };
        // The original reads both attributes as set: its schema gives them their default of 1.
        float("alpha").unwrap_or(1.0) == 1.0
            && float("beta").unwrap_or(1.0) == 1.0
            && s.dq_type(2) == Some(DataType::I32)
    }
}

/// Two DQ nodes for the values of a Where, the Where, and a Q, all of one type.
#[derive(Clone, Copy, Debug)]
pub struct WhereNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for WhereNodeGroupSelector {
    fn default() -> WhereNodeGroupSelector {
        WhereNodeGroupSelector { allow_16bit: true }
    }
}

impl NodeGroupSelector for WhereNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !s.check_qdq_nodes(Some(2), false) {
            return false;
        }
        let input = s.dq_type(0);
        input == s.dq_type(1) && input == s.q_type(0) && (self.allow_16bit || !is_16bit(input))
    }
}

/// How a [`BaseSelector`] adjusts the group before the action, as the original's `UpdateBuilder` of each selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuilderUpdate {
    /// Nothing.
    None,
    /// The first input is variadic.
    VariadicInput,
    /// The first output is variadic.
    VariadicOutput,
    /// Three inputs, the bias one optional.
    ThreeInputs,
}

/// A selector of the selector and action transformer, as the original's `BaseSelector`: the group of a
/// [`NodeGroupSelector`] as the nodes of an action.
pub struct BaseSelector {
    group: Box<dyn NodeGroupSelector>,
    update: BuilderUpdate,
}

impl BaseSelector {
    /// The selector of `group`.
    #[must_use]
    pub fn new(group: Box<dyn NodeGroupSelector>, update: BuilderUpdate) -> BaseSelector {
        BaseSelector { group, update }
    }
}

impl NodeSelector for BaseSelector {
    fn select(
        &self,
        graph: &Editor,
        weights: &[Weight<'_>],
        node: usize,
    ) -> Option<NodesToOptimize> {
        let group = get_qdq_selection(self.group.as_ref(), graph, weights, node)?;
        let mut inputs: Vec<Option<usize>> = group.dq_nodes.iter().map(|&n| Some(n)).collect();
        let outputs: Vec<Option<usize>> = group.q_nodes.iter().map(|&n| Some(n)).collect();
        if self.update == BuilderUpdate::ThreeInputs {
            inputs.resize(3, None);
        }
        let num_input_defs = (self.update == BuilderUpdate::VariadicInput).then_some(1);
        let num_output_defs = (self.update == BuilderUpdate::VariadicOutput).then_some(1);
        let nodes = NodesToOptimize::new(&inputs, node, &outputs, num_input_defs, num_output_defs);
        // The redundant Clip or Relu goes with the group: else the target stays, read by it, beside its replacement.
        Some(match group.redundant_clip {
            Some(clip) => nodes.with_trailing(clip),
            None => nodes,
        })
    }
}
