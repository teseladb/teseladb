// Origin: e98688f29a422a6e082730c9301ddc8ca88f456f2dd2781555c14bd09495d629
// Origin: 4d2230dea6e9ddbe8cd8f1cf51c173bc5a7ebfbf35e9f387813a065fd29269d8
//! The manager of Q/DQ selectors (026 FR-126), from the original's `selectors_actions/shared/utils`: one selector of
//! groups per operator, the groups of a graph and its node units.
//!
//! The original also takes the operators of its internal domain of NHWC layout, which the providers of other devices
//! write; the executor computes on CPU and has no such domain, so a node of the standard or the contrib domain is
//! looked at.

use super::selector_kinds::{
    BatchNormalizationNodeGroupSelector, ClipNodeGroupSelector, CumSumNodeGroupSelector,
    EinsumNodeGroupSelector, InstanceAndLayerNormalizationNodeGroupSelector,
    LogicalComparisonNodeGroupSelector, PadNodeGroupSelector, ReciprocalNodeGroupSelector,
    RmsNormalizationNodeGroupSelector, ScatterElementsNodeGroupSelector, TopKNodeGroupSelector,
};
use super::selectors::{
    BinaryNodeGroupSelector, ConvNodeGroupSelector, DropDqNodeGroupSelector,
    DropQdqNodeGroupSelector, GemmNodeGroupSelector, MatMulNodeGroupSelector, NodeGroupSelector,
    SplitNodeGroupSelector, UnaryNodeGroupSelector, VariadicNodeGroupSelector,
    WhereNodeGroupSelector, get_qdq_selection,
};
use crate::model::Weight;
use crate::onnx::normalize_domain;
use crate::optimize::graph_edit::{Editor, since_version};
use crate::optimize::node_unit::{NodeGroup, NodeUnit};

const MISC: &[(&str, &[i64])] = &[
    ("Gather", &[]),
    ("GatherElements", &[]),
    ("Reshape", &[]),
    ("Expand", &[]),
    ("Flatten", &[]),
    ("Transpose", &[]),
    ("MaxPool", &[12, 22]),
    ("Resize", &[]),
    ("Squeeze", &[]),
    ("Unsqueeze", &[]),
    ("Tile", &[]),
];
const DROP_DQ: &[&str] = &["ArgMax", "ArgMin"];
const UNARY: &[&str] = &[
    "AveragePool",
    "GlobalAveragePool",
    "GlobalMaxPool",
    "LeakyRelu",
    "ReduceMean",
    "ReduceMin",
    "ReduceMax",
    "ReduceProd",
    "ReduceSum",
    "Relu",
    "Gelu",
    "Elu",
    "HardSigmoid",
    "HardSwish",
    "Sigmoid",
    "Slice",
    "LogSoftmax",
    "Softmax",
    "Sqrt",
    "Atan",
    "Asin",
    "Sin",
    "Cos",
    "Sign",
    "Tanh",
    "Exp",
    "Log",
    "LRN",
    "Ceil",
    "Floor",
    "Round",
    "Abs",
    "Neg",
    "DepthToSpace",
    "SpaceToDepth",
    "LpNormalization",
];
const BINARY: &[&str] = &["Add", "Div", "Mul", "Pow", "Sub", "PRelu", "GridSample"];
const VARIADIC: &[&str] = &["Concat", "Max", "Min"];
const NORMALIZATION: &[&str] = &["InstanceNormalization", "LayerNormalization"];
const COMPARISON: &[&str] = &["Equal", "Greater", "GreaterOrEqual", "Less", "LessOrEqual"];

/// The operators of a selector and the versions of each it takes (none for every version).
type Entry = (Vec<(&'static str, &'static [i64])>, Box<dyn NodeGroupSelector>);

fn every_version(ops: &[&'static str]) -> Vec<(&'static str, &'static [i64])> {
    ops.iter().map(|&op| (op, &[][..])).collect()
}

/// One selector of groups per operator, as the original's `SelectorManager`.
pub struct SelectorManager {
    entries: Vec<Entry>,
}

impl Default for SelectorManager {
    fn default() -> SelectorManager {
        SelectorManager::new()
    }
}

impl SelectorManager {
    /// The selectors of the original, in its order.
    #[must_use]
    pub fn new() -> SelectorManager {
        let one = |op: &'static str| every_version(&[op]);
        let entries: Vec<Entry> = vec![
            (MISC.to_vec(), Box::new(DropQdqNodeGroupSelector::default())),
            (every_version(DROP_DQ), Box::new(DropDqNodeGroupSelector::default())),
            (every_version(UNARY), Box::new(UnaryNodeGroupSelector::default())),
            (one("Clip"), Box::new(ClipNodeGroupSelector::default())),
            (every_version(BINARY), Box::new(BinaryNodeGroupSelector::default())),
            (every_version(VARIADIC), Box::new(VariadicNodeGroupSelector::default())),
            (one("Split"), Box::new(SplitNodeGroupSelector::default())),
            (one("Conv"), Box::new(ConvNodeGroupSelector::default())),
            // ConvTranspose shares the selector of Conv: they have the same inputs and outputs.
            (one("ConvTranspose"), Box::new(ConvNodeGroupSelector::default())),
            (one("Einsum"), Box::new(EinsumNodeGroupSelector::default())),
            (one("Reciprocal"), Box::new(ReciprocalNodeGroupSelector::default())),
            (one("MatMul"), Box::new(MatMulNodeGroupSelector::default())),
            (one("Gemm"), Box::new(GemmNodeGroupSelector::default())),
            (
                every_version(NORMALIZATION),
                Box::new(InstanceAndLayerNormalizationNodeGroupSelector),
            ),
            (one("BatchNormalization"), Box::new(BatchNormalizationNodeGroupSelector::default())),
            (every_version(COMPARISON), Box::new(LogicalComparisonNodeGroupSelector)),
            (one("Where"), Box::new(WhereNodeGroupSelector::default())),
            (one("Pad"), Box::new(PadNodeGroupSelector)),
            (one("TopK"), Box::new(TopKNodeGroupSelector)),
            (one("CumSum"), Box::new(CumSumNodeGroupSelector)),
            (one("ScatterElements"), Box::new(ScatterElementsNodeGroupSelector)),
            (one("RMSNormalization"), Box::new(RmsNormalizationNodeGroupSelector)),
        ];
        SelectorManager { entries }
    }

    fn look_up(&self, op: &str) -> Option<(&[i64], &dyn NodeGroupSelector)> {
        self.entries.iter().find_map(|(ops, selector)| {
            ops.iter().find(|(o, _)| *o == op).map(|(_, v)| (*v, selector.as_ref()))
        })
    }

    /// The Q/DQ groups of a graph, in topological order, as the original's `GetQDQSelections`.
    #[must_use]
    pub fn qdq_selections(&self, graph: &Editor, weights: &[Weight<'_>]) -> Vec<NodeGroup> {
        let mut selections = Vec::new();
        // The graph is read, not changed: every node of the order is there.
        let nodes = graph.topological_order().into_iter().filter_map(|i| Some((i, graph.node(i)?)));
        for (index, node) in nodes {
            let domain = normalize_domain(&node.domain);
            if !domain.is_empty() && domain != teseladb_names::ONNX_DOMAIN_CONTRIB {
                continue;
            }
            let Some((versions, selector)) = self.look_up(&node.op_type) else { continue };
            if !versions.is_empty() && !since_version(node).is_some_and(|v| versions.contains(&v)) {
                continue;
            }
            selections.extend(get_qdq_selection(selector, graph, weights, index));
        }
        selections
    }
}

/// The node units of a graph: its Q/DQ groups, then each node left alone, as the original's `GetAllNodeUnits`; and
/// for each node of the graph, the unit it belongs to.
#[must_use]
pub fn all_node_units(
    graph: &Editor,
    weights: &[Weight<'_>],
) -> (Vec<NodeUnit>, Vec<(usize, usize)>) {
    let mut units = Vec::new();
    let mut unit_of: Vec<(usize, usize)> = Vec::new();
    for group in SelectorManager::new().qdq_selections(graph, weights) {
        let Ok(unit) = NodeUnit::group(graph, &group) else { continue };
        let index = units.len();
        for node in unit.all_nodes() {
            if !unit_of.iter().any(|&(n, _)| n == node) {
                unit_of.push((node, index));
            }
        }
        units.push(unit);
    }
    for node in graph.topological_order() {
        if unit_of.iter().any(|&(n, _)| n == node) {
            continue;
        }
        unit_of.push((node, units.len()));
        units.push(NodeUnit::single(graph, node));
    }
    (units, unit_of)
}
