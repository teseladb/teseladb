// Origin: 2a2dd17fecb40de0916b78b841a5983bba3deb35e7a664ff6c2402a4a864d77b
// Origin: 655faa8960c46df160e090b8b7065221ffa5612ee6653e23f6c3c97a6b5ff2c7
//! The actions of Q/DQ groups (026 FR-126), from the original's `qdq_actions`: the replacement of a group by the
//! operator of quantized values that computes it (QLinear operators, QGemm, MatMulIntegerToFloat), or of a Split
//! between equal Q and DQ nodes by a Split of the quantized values.
//!
//! Before a replacement, each Q and DQ node of the group without a zero point gets one of zero, as the original's
//! `SetOptionalZeroPoint`: the operator that replaces them reads it. The original's action that turns a DQ before a
//! MatMul into a MatMulNBits is out with that operator.

use crate::model::{AttrValue, Attribute, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, since_version};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME, ZERO_POINT_ID};
use crate::optimize::selector_action::{
    Action, ArgType, NodeAndMoveInfo, NodeLocation, NodeType, NodesToOptimize, Replace,
    ReplaceWithNew, move_all, move_and_append,
};
use crate::tensor::DataType;

use super::util::value_dtype;

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
/// The name of the zero point of `i8` the replacements add, as the original names it.
const ZERO_POINT_I8: &str = "init_optional_zero_point_int8_b33fd0fa-cd7b-4b10-ae5a-df64cabfe1f8";
/// The name of the zero point of `u8`.
const ZERO_POINT_U8: &str = "init_optional_zero_point_uint8_b33f88f7-c464-43e3-8692-97ac832bb14a";

const fn input(index: usize) -> NodeLocation {
    NodeLocation { kind: NodeType::Input, index }
}
const TARGET: NodeLocation = NodeLocation { kind: NodeType::Target, index: 0 };
const Q: NodeLocation = NodeLocation { kind: NodeType::Output, index: 0 };

/// The scale and the zero point of the Q, then its outputs.
fn q_scale_zero_point_and_outputs() -> [NodeAndMoveInfo; 3] {
    [
        move_and_append(Q, ArgType::Input, 1, ArgType::Input, false, false),
        move_and_append(Q, ArgType::Input, 2, ArgType::Input, false, false),
        move_all(Q, ArgType::Output, false),
    ]
}

/// The moves of a node of one DQ input, as the original's `UnaryMoves`.
fn unary_moves() -> Vec<NodeAndMoveInfo> {
    let mut moves = vec![move_all(input(0), ArgType::Input, false)];
    moves.extend(q_scale_zero_point_and_outputs());
    moves
}

/// The moves of a node of two DQ inputs, as the original's `BinaryMoves`.
fn binary_moves() -> Vec<NodeAndMoveInfo> {
    let mut moves =
        vec![move_all(input(0), ArgType::Input, false), move_all(input(1), ArgType::Input, false)];
    moves.extend(q_scale_zero_point_and_outputs());
    moves
}

/// The moves of a node of a variadic DQ input, as the original's `VariadicMoves`: the scale and zero point of the Q
/// first.
fn variadic_moves() -> Vec<NodeAndMoveInfo> {
    let [scale, zero_point, outputs] = q_scale_zero_point_and_outputs();
    vec![scale, zero_point, move_all(input(0), ArgType::Input, false), outputs]
}

/// The moves of a Conv, as the original's `ConvMoves`: the bias after the scale and zero point of the Q.
fn conv_moves() -> Vec<NodeAndMoveInfo> {
    let [scale, zero_point, outputs] = q_scale_zero_point_and_outputs();
    vec![
        move_all(input(0), ArgType::Input, false),
        move_all(input(1), ArgType::Input, false),
        scale,
        zero_point,
        move_and_append(input(2), ArgType::Input, 0, ArgType::Input, true, false),
        outputs,
    ]
}

/// The moves of a Where, as the original's `WhereMoves`: its condition first.
fn where_moves() -> Vec<NodeAndMoveInfo> {
    let mut moves = vec![move_and_append(TARGET, ArgType::Input, 0, ArgType::Input, false, false)];
    moves.extend(binary_moves());
    moves
}

/// The moves of a Split of quantized values, as the original's `SplitReplacer`.
fn split_moves(has_split_as_input: bool) -> Vec<NodeAndMoveInfo> {
    let mut moves =
        vec![move_and_append(input(0), ArgType::Input, 0, ArgType::Input, false, false)];
    if has_split_as_input {
        moves.push(move_and_append(TARGET, ArgType::Input, 1, ArgType::Input, true, false));
    }
    moves.push(move_all(Q, ArgType::Output, false));
    moves
}

/// The moves of a MatMulIntegerToFloat, as the original's `MatMulIntToFloatReplacer`.
fn matmul_integer_to_float_moves() -> Vec<NodeAndMoveInfo> {
    let mut moves: Vec<NodeAndMoveInfo> = (0..3)
        .flat_map(|k| {
            [0, 1].map(|dq| {
                move_and_append(input(dq), ArgType::Input, k, ArgType::Input, false, false)
            })
        })
        .collect();
    moves.push(move_all(TARGET, ArgType::Output, false));
    moves
}

/// The moves of a QGemm, as the original's `GetGemmMoveInfo`: the outputs of the Q when there is one, those of the Gemm
/// otherwise.
fn gemm_moves(q_exists: bool) -> Vec<NodeAndMoveInfo> {
    let mut moves = vec![
        move_all(input(0), ArgType::Input, false),
        move_all(input(1), ArgType::Input, false),
        move_and_append(input(2), ArgType::Input, 0, ArgType::Input, true, true),
    ];
    if q_exists {
        moves.extend(q_scale_zero_point_and_outputs());
    } else {
        moves.push(move_all(TARGET, ArgType::Output, false));
    }
    moves
}

/// What replaces a group.
#[derive(Clone, Copy, Debug)]
enum Replacement {
    /// The QLinear version of the target, of a domain, with these moves.
    QLinear(&'static str, fn() -> Vec<NodeAndMoveInfo>),
    /// A fixed operator of a domain with these moves.
    Fixed(&'static str, &'static str, fn() -> Vec<NodeAndMoveInfo>),
    /// A Split of the quantized values.
    Split(bool),
}

impl ReplaceWithNew for Replacement {
    fn op_type(&self, graph: &Editor, selected: &NodesToOptimize) -> String {
        match self {
            Replacement::QLinear(..) => {
                let target = graph.node(selected.target()).map_or("", |n| n.op_type.as_str());
                format!("QLinear{target}")
            }
            Replacement::Fixed(_, op, _) => (*op).to_string(),
            Replacement::Split(_) => "Split".to_string(),
        }
    }

    fn domain(&self, _: &Editor, _: &NodesToOptimize) -> String {
        match self {
            Replacement::QLinear(domain, _) | Replacement::Fixed(domain, _, _) => {
                (*domain).to_string()
            }
            Replacement::Split(_) => STANDARD.to_string(),
        }
    }

    fn extra_attributes(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<Attribute> {
        // The QLinearSoftmax takes the opset of the Softmax it replaces, as the original's
        // `UnaryReplaceWithQLinear::ExtraAttributes`.
        let Some(target) = graph
            .node(selected.target())
            .filter(|t| matches!(self, Replacement::QLinear(..)) && t.op_type == "Softmax")
        else {
            return Vec::new();
        };
        let opset = since_version(target).unwrap_or(target.version);
        vec![Attribute { name: "opset".to_string(), value: AttrValue::Int(opset) }]
    }

    fn value_moves(&self, _: &Editor, _: &NodesToOptimize) -> Vec<NodeAndMoveInfo> {
        match self {
            Replacement::QLinear(_, moves) | Replacement::Fixed(_, _, moves) => moves(),
            Replacement::Split(has_split_as_input) => split_moves(*has_split_as_input),
        }
    }
}

/// Gives each Q and DQ node of the group a zero point of zero when it has none, as the original's
/// `SetOptionalZeroPoint`: of `i8` for a DQ of `i8` values, of `u8` otherwise. The two zero points are one weight
/// each, shared by every node that needs them.
fn set_optional_zero_points(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    selected: &NodesToOptimize,
) {
    // The Q and DQ nodes of no zero point, each with whether it is a DQ of `i8` values.
    let missing: Vec<(usize, bool)> = selected
        .all_nodes()
        .into_iter()
        .filter_map(|node| {
            let n = graph.node(node)?;
            let (is_dq, is_q) = (n.op_type == DQ_OP_NAME, n.op_type == Q_OP_NAME);
            let has_zp = n.inputs.get(ZERO_POINT_ID).copied().flatten().is_some();
            let input = n.inputs.first().copied().flatten();
            ((is_dq || is_q) && !has_zp)
                .then(|| (node, is_dq && value_dtype(graph, input) == Some(DataType::I8)))
        })
        .collect();
    for (node, signed) in missing {
        let (name, dtype) =
            if signed { (ZERO_POINT_I8, DataType::I8) } else { (ZERO_POINT_U8, DataType::U8) };
        let value = match graph.constant_initializer(name, false).and(graph.value_id(name)) {
            Some(value) => value,
            None => graph.add_initializer(weights, name, dtype, Vec::new(), vec![0]),
        };
        // An input of no name is replaced; a node of two inputs gets a third.
        graph.replace_node_input(node, ZERO_POINT_ID, value);
    }
}

/// A replacement of a Q/DQ group, as the original's actions built on `QDQReplaceWithNew`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QdqReplaceAction {
    /// One DQ input, a QLinear operator of a domain (`UnaryReplaceWithQLinear`).
    Unary(&'static str),
    /// Two DQ inputs (`BinaryReplaceWithQLinear`).
    Binary(&'static str),
    /// A variadic DQ input (`VariadicReplaceWithQLinear`).
    Variadic(&'static str),
    /// A QLinearConv (`ConvReplaceWithQLinear`).
    Conv,
    /// A QLinearWhere (`WhereReplaceWithQLinear`).
    Where,
    /// A QLinearMatMul with a Q, a MatMulIntegerToFloat without (`MatMulReplaceWithQLinear`).
    MatMul,
    /// A Split of quantized values (`SplitReplaceWithQuant`).
    Split,
    /// A QGemm, of float output without a Q (`GemmReplaceWithQuant`).
    Gemm,
}

impl QdqReplaceAction {
    fn replacement(self, graph: &Editor, selected: &NodesToOptimize) -> Replacement {
        match self {
            QdqReplaceAction::Unary(domain) => Replacement::QLinear(domain, unary_moves),
            QdqReplaceAction::Binary(domain) => Replacement::QLinear(domain, binary_moves),
            QdqReplaceAction::Variadic(domain) => Replacement::QLinear(domain, variadic_moves),
            QdqReplaceAction::Conv => Replacement::QLinear(STANDARD, conv_moves),
            QdqReplaceAction::Where => Replacement::QLinear(CONTRIB, where_moves),
            QdqReplaceAction::MatMul if selected.num_outputs == 0 => {
                Replacement::Fixed(CONTRIB, "MatMulIntegerToFloat", matmul_integer_to_float_moves)
            }
            QdqReplaceAction::MatMul => Replacement::Fixed(STANDARD, "QLinearMatMul", binary_moves),
            QdqReplaceAction::Split => {
                // The `split` attribute became an optional input at opset 13.
                let target = graph.node(selected.target());
                Replacement::Split(target.is_some_and(|t| {
                    since_version(t).is_some_and(|v| v >= 13) && t.inputs.len() == 2
                }))
            }
            QdqReplaceAction::Gemm if selected.num_outputs == 0 => {
                Replacement::Fixed(CONTRIB, "QGemm", || gemm_moves(false))
            }
            QdqReplaceAction::Gemm => Replacement::Fixed(CONTRIB, "QGemm", || gemm_moves(true)),
        }
    }
}

impl Action for QdqReplaceAction {
    fn run(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
    ) -> Result<(), OptimizeError> {
        // QGemm takes no beta, as the original's `RemoveAttrBeta`.
        if let Some(target) =
            graph.node_mut(selected.target()).filter(|_| *self == QdqReplaceAction::Gemm)
        {
            target.attributes.retain(|a| a.name != "beta");
        }
        set_optional_zero_points(graph, weights, selected);
        Replace(self.replacement(graph, selected)).run(graph, weights, selected)
    }
}
