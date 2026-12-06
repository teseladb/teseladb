// Origin: 3a481fcaa429c9efa802940e56e89184d58fc861c20e2fc17f2e5862d75609ce
// Origin: cfa4a83e545399f312d7f562ccdd379cfb7788302219f3bf2b49d37d31adc28f
//! The selector and action transformer of Q/DQ groups (026 FR-126), from the original's
//! `QDQSelectorActionTransformer`: the registrations of its CPU build, in its order.
//!
//! Every node of the executor computes on CPU, so the original's lists of providers of each rule all hold. Its rule of
//! a DQ before a MatMul or Gemm that becomes a MatMulNBits is out with that operator (`import/runtime-files.tsv`).
//! Whether a group of signed 8-bit values becomes an operator of them is the caller's to say (`is_int8_allowed`):
//! the original decides it by the target of its build.

use super::actions::QdqReplaceAction;
use super::selectors::{
    BaseSelector, BinaryNodeGroupSelector, BuilderUpdate, ConvNodeGroupSelector,
    DropDqNodeGroupSelector, DropQdqNodeGroupSelector, GemmNodeGroupSelector,
    MatMulNodeGroupSelector, NodeGroupSelector, SplitNodeGroupSelector, UnaryNodeGroupSelector,
    VariadicNodeGroupSelector, WhereNodeGroupSelector,
};
use crate::model::Weight;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::GraphTransformer;
use crate::optimize::selector_action::{
    ArgType, Merge, MergeIntoTargetFixed, NodeLocation, NodeType, OpVersions,
    SelectorActionRegistry, SelectorActionTransformer, move_to_slot,
};

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

fn selector(group: impl NodeGroupSelector + 'static, update: BuilderUpdate) -> Box<BaseSelector> {
    Box::new(BaseSelector::new(Box::new(group), update))
}

fn every_version(ops: &[&'static str]) -> Vec<OpVersions<'static>> {
    ops.iter().map(|&op| (op, STANDARD, &[][..])).collect()
}

/// The merge into the target of the value of the DQ and, unless `dq_only`, of the outputs of the Q.
fn drop_action(dq_only: bool) -> Box<Merge<MergeIntoTargetFixed>> {
    let dq = NodeLocation { kind: NodeType::Input, index: 0 };
    let q = NodeLocation { kind: NodeType::Output, index: 0 };
    let mut moves = vec![move_to_slot(dq, ArgType::Input, 0, ArgType::Input, 0)];
    if !dq_only {
        moves.push(move_to_slot(q, ArgType::Output, 0, ArgType::Output, 0));
    }
    Box::new(Merge(MergeIntoTargetFixed::new(moves)))
}

/// The rules of the original, in its order (`CreateSelectorActionRegistry`).
fn registry(is_int8_allowed: bool) -> SelectorActionRegistry {
    let mut r = SelectorActionRegistry::default();
    let split = SplitNodeGroupSelector { req_equal_quant_params: true };
    r.register(
        "dropSplitQDQ",
        &every_version(&["Split"]),
        selector(split, BuilderUpdate::VariadicOutput),
        Box::new(QdqReplaceAction::Split),
    );
    // MaxPool and Resize have no 16-bit kernel, and a scale that is not positive changes the order of the values a
    // MaxPool or a reduction to the extremum compares.
    let no_16bit = DropQdqNodeGroupSelector { allow_16bit: false, allow_nonpositive_scale: true };
    r.register(
        "drop_no_int16_support",
        &every_version(&["DepthToSpace", "Resize"]),
        selector(no_16bit, BuilderUpdate::None),
        drop_action(false),
    );
    let positive = DropQdqNodeGroupSelector { allow_16bit: false, allow_nonpositive_scale: false };
    r.register(
        "drop_no_int16_support_and_positive_scale",
        &[
            ("MaxPool", STANDARD, &[12, 22]),
            ("ReduceMax", STANDARD, &[]),
            ("ReduceMin", STANDARD, &[]),
        ],
        selector(positive, BuilderUpdate::None),
        drop_action(false),
    );
    let drop = DropQdqNodeGroupSelector { allow_16bit: true, allow_nonpositive_scale: true };
    let drop_ops = [
        "Expand",
        "Flatten",
        "Gather",
        "GatherElements",
        "Reshape",
        "Slice",
        "Squeeze",
        "Tile",
        "Transpose",
        "Unsqueeze",
    ];
    r.register(
        "drop",
        &every_version(&drop_ops),
        selector(drop, BuilderUpdate::None),
        drop_action(false),
    );
    r.register(
        "dropDQ",
        &every_version(&["ArgMax"]),
        selector(DropDqNodeGroupSelector { allow_16bit: false }, BuilderUpdate::None),
        drop_action(true),
    );
    let unary = UnaryNodeGroupSelector { allow_16bit: false };
    r.register(
        "1DQ",
        &every_version(&["AveragePool", "GlobalAveragePool", "Sigmoid"]),
        selector(unary, BuilderUpdate::None),
        Box::new(QdqReplaceAction::Unary(CONTRIB)),
    );
    r.register(
        "1DQ_CPU",
        &every_version(&["LeakyRelu", "Softmax"]),
        selector(unary, BuilderUpdate::None),
        Box::new(QdqReplaceAction::Unary(CONTRIB)),
    );
    r.register(
        "2DQ",
        &every_version(&["Add", "Mul"]),
        selector(BinaryNodeGroupSelector { allow_16bit: false }, BuilderUpdate::None),
        Box::new(QdqReplaceAction::Binary(CONTRIB)),
    );
    r.register(
        "*DQ",
        &every_version(&["Concat"]),
        selector(VariadicNodeGroupSelector { allow_16bit: false }, BuilderUpdate::VariadicInput),
        Box::new(QdqReplaceAction::Variadic(CONTRIB)),
    );
    let conv = ConvNodeGroupSelector { int8_allowed: is_int8_allowed, allow_16bit: false };
    r.register(
        "Conv",
        &every_version(&["Conv"]),
        selector(conv, BuilderUpdate::ThreeInputs),
        Box::new(QdqReplaceAction::Conv),
    );
    let matmul = MatMulNodeGroupSelector {
        int8_allowed: is_int8_allowed,
        matmulintegertofloat_allowed: true,
        allow_16bit: false,
    };
    r.register(
        "MatMul",
        &every_version(&["MatMul"]),
        selector(matmul, BuilderUpdate::None),
        Box::new(QdqReplaceAction::MatMul),
    );
    r.register(
        "Gemm",
        &every_version(&["Gemm"]),
        selector(GemmNodeGroupSelector { allow_16bit: false }, BuilderUpdate::ThreeInputs),
        Box::new(QdqReplaceAction::Gemm),
    );
    r.register(
        "Where",
        &every_version(&["Where"]),
        selector(WhereNodeGroupSelector { allow_16bit: false }, BuilderUpdate::None),
        Box::new(QdqReplaceAction::Where),
    );
    r
}

/// Replaces Q/DQ groups by the operators of quantized values that compute them, and drops the Q and DQ nodes around
/// operators that move data alone.
pub struct QdqSelectorActionTransformer(SelectorActionTransformer);

impl QdqSelectorActionTransformer {
    /// The transformer; `is_int8_allowed` lets a Conv or MatMul of signed 8-bit values become an operator of them.
    #[must_use]
    pub fn new(is_int8_allowed: bool) -> QdqSelectorActionTransformer {
        QdqSelectorActionTransformer(SelectorActionTransformer::new(
            "QDQSelectorActionTransformer",
            registry(is_int8_allowed),
        ))
    }
}

impl GraphTransformer for QdqSelectorActionTransformer {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        self.0.apply_impl(graph, weights, level)
    }
}
