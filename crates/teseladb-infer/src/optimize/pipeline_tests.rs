// Origin: 709520f269879b5962b3c93b5576dea2ab2996f2bedb58bf8b72229c624acded
// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The optimization pipeline (026 T295, FR-126): the original's tests of its transformer lists and of its
//! transformer manager, the three levels in the original's order, the same graph out of two runs, a second pass that
//! changes nothing and no transformer that depends on the CPU. The comparison of each optimized test graph with the
//! graph as loaded, run by the executor with the registry of the kernels, is in the kernels crate
//! (`teseladb-infer-ops`, `tests::pipeline`), which owns that registry.

use std::cell::Cell;
use std::collections::BTreeSet;

use super::OptimizeError;
use super::basic::elimination::{CommonSubexpressionElimination, EliminateIdentity};
use super::basic::test_kernels::registry;
use super::graph_edit::Editor;
use super::pipeline::{
    PipelineOptions, TransformerLevel, TransformerManager, manager, optimize, rewrite_rules,
    rule_based_transformer, rule_based_transformer_name, transformers,
};
use super::rule::{GraphTransformer, RuleBasedTransformer};
use super::tests::{Builder, ty};
use crate::model::{AttrValue, Weight};
use crate::tensor::DataType;

/// The names of the transformers of each level, in the original's order, of those the inventory marks translated.
const LEVEL1: &[&str] = &[
    "Level1_RuleBasedTransformer",
    "DoubleQDQPairsRemover",
    "ConstantSharing",
    "CommonSubexpressionElimination",
    "ConstantFolding",
    "MatMulAddFusion",
    "ReshapeFusion",
    "GeluFusionL1",
    "LayerNormFusionL1",
    "QDQPropagationTransformer",
    "WeightBiasQuantization",
    "EnsureUniqueDQForNodeUnit",
    "WhereDummyDq",
    "TransposeOptimizer",
];
const LEVEL2: &[&str] = &[
    "Level2_RuleBasedTransformer",
    "TransposeOptimizer_CPUExecutionProvider",
    "QDQSelectorActionTransformer",
    "GemmActivationFusion",
    "MatMulIntegerToFloatFusion",
    "DynamicQuantizeMatMulFusion",
    "ConvActivationFusion",
    "GeluFusionL2",
    "LayerNormFusionL2",
    "SimplifiedLayerNormFusion",
    "AttentionFusion",
    "EmbedLayerNormFusion",
    "GatherSliceToSplitFusion",
    "GatherToSliceFusion",
    "MatmulTransposeFusion",
    "BiasGeluFusion",
    "MatMulAddFusion",
    "SkipLayerNormFusion",
    "BiasSkipLayerNormFusion",
    "FastGeluFusion",
    "QuickGeluFusion",
    "BiasSoftmaxFusion",
    "MatMulScaleFusion",
    "QDQFinalCleanupTransformer",
];
const LEVEL3: &[&str] = &["ConvAddActivationFusion"];

/// The rules of the first level, in the original's order.
const LEVEL1_RULES: &[&str] = &[
    "EliminateIdentity",
    "EliminateSlice",
    "UnsqueezeElimination",
    "EliminateDropout",
    "ExpandElimination",
    "CastElimination",
    "PreShapeNodeElimination",
    "NoopElimination",
    "DivMulFusion",
    "FuseReluClip",
    "GemmSumFusion",
    "GemmTransposeFusion",
    "NotWhereFusion",
    "ConvAddFusion",
    "ConvMulFusion",
    "ConvBNFusion",
    "PadFusion",
    "MatmulBNFusion",
];
const LEVEL2_RULES: &[&str] = &["ClipQuantRewrite", "ReluQuantRewrite", "GemmTransposeFusion"];

fn disabled(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_string()).collect()
}

#[test]
fn the_three_levels_run_their_transformers_in_the_original_order() {
    let kernels = registry();
    let manager = manager(&PipelineOptions::default(), &kernels).expect("the pipeline");
    assert_eq!(manager.names(TransformerLevel::Level1), LEVEL1);
    assert_eq!(manager.names(TransformerLevel::Level2), LEVEL2);
    assert_eq!(manager.names(TransformerLevel::Level3), LEVEL3);
    assert_eq!(
        TransformerLevel::ALL,
        [TransformerLevel::Level1, TransformerLevel::Level2, TransformerLevel::Level3]
    );
}

#[test]
fn the_rules_of_each_level_are_the_original_ones_in_its_order() {
    let names = |level| {
        rewrite_rules(level, &BTreeSet::new(), false)
            .iter()
            .map(|r| r.name().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(TransformerLevel::Level1), LEVEL1_RULES);
    assert_eq!(names(TransformerLevel::Level2), LEVEL2_RULES);
    assert!(names(TransformerLevel::Level3).is_empty());
    assert!(rule_based_transformer(TransformerLevel::Level3, &BTreeSet::new(), false).is_none());
    let with_chain = rewrite_rules(TransformerLevel::Level1, &BTreeSet::new(), true);
    assert_eq!(with_chain[6].name(), "CastChainElimination");
}

// GraphTransformerUtilsTests.TestGenerateRewriterules
#[test]
fn generate_rewrite_rules() {
    let rules = rewrite_rules(TransformerLevel::Level1, &BTreeSet::new(), false);
    assert!(!rules.is_empty());
    let disable_list = disabled(&["EliminateIdentity", "ConvAddFusion"]);
    for rule in rewrite_rules(TransformerLevel::Level1, &disable_list, false) {
        assert!(!disable_list.contains(rule.name()));
    }
}

// GraphTransformerUtilsTests.TestGenerateGraphTransformers
#[test]
fn generate_graph_transformers() {
    let kernels = registry();
    let options = PipelineOptions {
        disabled: disabled(&["EliminateIdentity", "ConstantFolding", "ConvActivationFusion"]),
        ..PipelineOptions::default()
    };
    let all = transformers(TransformerLevel::Level1, &PipelineOptions::default(), &kernels);
    let filtered = transformers(TransformerLevel::Level1, &options, &kernels);
    assert_eq!(filtered.len(), all.len() - 1);
    let name = rule_based_transformer_name(TransformerLevel::Level1);
    assert!(filtered.iter().any(|t| t.name() == name));
    let rules = rule_based_transformer(TransformerLevel::Level1, &options.disabled, false)
        .expect("the rules of level 1");
    assert_eq!(rules.rules_count(), LEVEL1_RULES.len() - 1);
    let all = transformers(TransformerLevel::Level2, &PipelineOptions::default(), &kernels);
    let filtered = transformers(TransformerLevel::Level2, &options, &kernels);
    assert_eq!(filtered.len(), all.len() - 1);
}

/// The session's switches: no Q/DQ optimizers and no double Q/DQ remover, the Gelu approximation, and every rule
/// left out, which leaves the levels without their transformers of rules.
#[test]
fn the_switches_of_the_session_add_and_remove_their_transformers() {
    let kernels = registry();
    let options = PipelineOptions {
        disable_quant_qdq: true,
        disable_double_qdq_remover: true,
        enable_gelu_approximation: true,
        disabled: LEVEL1_RULES.iter().chain(LEVEL2_RULES).map(|n| (*n).to_string()).collect(),
        ..PipelineOptions::default()
    };
    let names = |level| {
        transformers(level, &options, &kernels)
            .iter()
            .map(|t| t.name().to_string())
            .collect::<Vec<_>>()
    };
    let level1 = names(TransformerLevel::Level1);
    let left_out = [
        "Level1_RuleBasedTransformer",
        "DoubleQDQPairsRemover",
        "QDQPropagationTransformer",
        "WeightBiasQuantization",
        "EnsureUniqueDQForNodeUnit",
        "WhereDummyDq",
    ];
    let expected: Vec<&str> = LEVEL1.iter().copied().filter(|n| !left_out.contains(n)).collect();
    assert_eq!(level1, expected);
    let level2 = names(TransformerLevel::Level2);
    assert!(
        !level2
            .iter()
            .any(|n| n == "Level2_RuleBasedTransformer" || n == "QDQSelectorActionTransformer")
    );
    assert!(level2.iter().any(|n| n == "GeluApproximation"));
    assert_eq!(level2.len(), LEVEL2.len() - 1);
}

// GraphTransformationTests.RegisterDuplicateTransformerNameFailsPerLevel
#[test]
fn register_duplicate_transformer_name_fails_per_level() {
    let mut manager = TransformerManager::new(5);
    manager
        .register(Box::new(CommonSubexpressionElimination), TransformerLevel::Level1)
        .expect("the first one");
    let duplicate =
        manager.register(Box::new(CommonSubexpressionElimination), TransformerLevel::Level1);
    let error = duplicate.expect_err("a second one of the same name at the same level");
    assert!(error.message.contains("already registered"), "{error}");
    manager
        .register(Box::new(CommonSubexpressionElimination), TransformerLevel::Level2)
        .expect("the same name at another level");
}

/// `abs-id-max`: Abs, Identity and Max.
fn abs_id_max() -> Builder {
    let mut b = Builder::named("abs-id-max");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("abs", "Abs", &["x"], &["a"]);
    b.node("id", "Identity", &["a"], &["b"]);
    b.node("max", "Max", &["b", "x"], &["y"]);
    b.typed("a", ty(DataType::F32, &[2, 3]));
    b.typed("b", ty(DataType::F32, &[2, 3]));
    b.typed("y", ty(DataType::F32, &[2, 3]));
    b.output("y");
    b
}

fn count(b: &Builder, op: &str) -> usize {
    b.graph.nodes.iter().filter(|n| n.op_type == op).count()
}

// GraphTransformationTests.IdentityElimination
#[test]
fn identity_elimination() {
    let mut b = abs_id_max();
    assert_eq!(count(&b, "Identity"), 1);
    let mut rules = RuleBasedTransformer::new("RuleTransformer1");
    rules.register(Box::new(EliminateIdentity));
    let mut manager = TransformerManager::new(5);
    manager.register(Box::new(rules), TransformerLevel::Level1).expect("registered");
    manager
        .apply_transformers(TransformerLevel::Level1, &mut b.graph, &mut b.weights)
        .expect("applied");
    assert_eq!(count(&b, "Identity"), 0);
}

/// A transformer that counts its runs and reports a change on each of the first `changes` of them.
struct Counting<'c> {
    name: &'static str,
    once: bool,
    runs: &'c Cell<usize>,
    changes: usize,
}

impl GraphTransformer for Counting<'_> {
    fn name(&self) -> &str {
        self.name
    }

    fn should_only_apply_once(&self) -> bool {
        self.once
    }

    fn apply_impl(
        &self,
        _: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        _: usize,
    ) -> Result<bool, OptimizeError> {
        self.runs.set(self.runs.get() + 1);
        Ok(self.runs.get() <= self.changes)
    }
}

// GraphTransformerManager::ApplyTransformers: up to the steps, while the graph changes, a transformer that should
// apply once on the first step alone.
#[test]
fn a_level_runs_while_the_graph_changes_and_an_apply_once_transformer_runs_once() {
    let (again, once) = (Cell::new(0), Cell::new(0));
    let mut manager = TransformerManager::new(5);
    let changing = Counting { name: "Again", once: false, runs: &again, changes: 2 };
    let single = Counting { name: "Once", once: true, runs: &once, changes: 5 };
    manager.register(Box::new(changing), TransformerLevel::Level1).expect("registered");
    manager.register(Box::new(single), TransformerLevel::Level1).expect("registered");
    let mut b = abs_id_max();
    let changed = manager
        .apply_transformers(TransformerLevel::Level1, &mut b.graph, &mut b.weights)
        .expect("applied");
    assert!(changed);
    assert_eq!(again.get(), 3, "two steps that change the graph and one that does not");
    assert_eq!(once.get(), 1);
    let (capped, never) = (Cell::new(0), Cell::new(0));
    let mut manager = TransformerManager::new(2);
    let always = Counting { name: "Always", once: false, runs: &capped, changes: usize::MAX };
    manager.register(Box::new(always), TransformerLevel::Level2).expect("registered");
    manager
        .apply_transformers(TransformerLevel::Level2, &mut b.graph, &mut b.weights)
        .expect("applied");
    assert_eq!(capped.get(), 2, "no more than the steps");
    assert!(
        !manager
            .apply_transformers(TransformerLevel::Level3, &mut b.graph, &mut b.weights)
            .expect("a level of no transformers")
    );
    assert_eq!(never.get(), 0);
}

/// An encoder-like graph with something for each level: an Identity, a MatMul and its bias Add, the erf form of a
/// Gelu, a Transpose pair and a Conv with its Relu.
fn encoder_like() -> Builder {
    let mut b = Builder::named("encoder-like");
    b.input("x", ty(DataType::F32, &[2, 4]));
    b.f32_weight("w", &[4, 4], &(0..16).map(|i| i as f32 / 16.0).collect::<Vec<_>>());
    b.f32_weight("bias", &[4], &[0.5, -0.5, 0.25, -0.25]);
    b.f32_weight("sqrt2", &[], &[std::f32::consts::SQRT_2]);
    b.f32_weight("one", &[], &[1.0]);
    b.f32_weight("half", &[], &[0.5]);
    b.node("id", "Identity", &["x"], &["x1"]);
    b.node("mm", "MatMul", &["x1", "w"], &["m"]);
    b.node("add", "Add", &["m", "bias"], &["h"]);
    b.node("div", "Div", &["h", "sqrt2"], &["d"]);
    b.node("erf", "Erf", &["d"], &["e"]);
    b.node("add1", "Add", &["e", "one"], &["e1"]);
    b.node("mul", "Mul", &["h", "e1"], &["g0"]);
    b.node("mul_half", "Mul", &["g0", "half"], &["g"]);
    let t1 = b.node("t1", "Transpose", &["g"], &["t"]);
    b.attribute(t1, "perm", AttrValue::Ints(vec![1, 0]));
    let t2 = b.node("t2", "Transpose", &["t"], &["y"]);
    b.attribute(t2, "perm", AttrValue::Ints(vec![1, 0]));
    for (name, dims) in [
        ("x1", [2, 4]),
        ("m", [2, 4]),
        ("h", [2, 4]),
        ("d", [2, 4]),
        ("e", [2, 4]),
        ("e1", [2, 4]),
        ("g0", [2, 4]),
        ("g", [2, 4]),
        ("t", [4, 2]),
        ("y", [2, 4]),
    ] {
        b.typed(name, ty(DataType::F32, &dims));
    }
    b.output("y");
    b
}

fn optimized(mut b: Builder) -> (Builder, bool) {
    let kernels = registry();
    let changed = optimize(&mut b.graph, &mut b.weights, &PipelineOptions::default(), &kernels)
        .expect("optimized");
    (b, changed)
}

#[test]
fn the_pipeline_fuses_the_encoder_like_graph() {
    let (b, changed) = optimized(encoder_like());
    assert!(changed);
    assert_eq!(count(&b, "Identity"), 0);
    assert_eq!(count(&b, "Transpose"), 0);
    assert_eq!(count(&b, "Erf"), 0);
    let ops: Vec<&str> = b.graph.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["Gemm", "Gelu"], "MatMulAddFusion, then the Gelu fusion of level 2");
}

#[test]
fn two_runs_give_the_same_graph() {
    let (first, _) = optimized(encoder_like());
    let (second, _) = optimized(encoder_like());
    assert_eq!(first.graph, second.graph);
    assert_eq!(first.weights, second.weights);
}

#[test]
fn a_second_pass_changes_nothing() {
    let (once, _) = optimized(encoder_like());
    let (twice, changed) =
        optimized(Builder { graph: once.graph.clone(), weights: once.weights.clone() });
    assert!(!changed);
    assert_eq!(once.graph, twice.graph);
    assert_eq!(once.weights, twice.weights);
}

/// Q, DQ, Q and DQ of the contributed domain alone, of the same scale and zero point, the first Q's output a graph
/// output: a graph with no standard node.
fn contributed_double_qdq() -> Builder {
    const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
    let mut b = Builder::named("contributed-double-qdq");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.f32_weight("scale", &[], &[0.003]);
    b.u8_weight("zp", 127);
    let names = ["q0", "dq1", "q2", "dq3"];
    let mut input = "x";
    for (i, name) in names.iter().enumerate() {
        let op = if i % 2 == 0 { "QuantizeLinear" } else { "DequantizeLinear" };
        b.node_in(CONTRIB, 1, name, op, &[input, "scale", "zp"], &[name]);
        let dtype = if i % 2 == 0 { DataType::U8 } else { DataType::F32 };
        b.typed(name, ty(dtype, &[2, 3]));
        input = name;
    }
    b.output("q0");
    b.output("dq3");
    b
}

// The transpose optimizer reads the standard opset the model imports, as the original's `ApiGraph::Opset("")`: in a
// graph of contributed nodes alone it still removes the DQ and Q pair in the middle (QDQTransformerTests.
// DoubleQDQ_Without_Last_Node_Being_Output with the contributed nodes).
#[test]
fn the_transpose_optimizer_reads_the_standard_opset_of_the_model() {
    let kernels = registry();
    let mut b = contributed_double_qdq();
    let options = PipelineOptions { standard_opset: Some(12), ..PipelineOptions::default() };
    let manager = manager(&options, &kernels).expect("the pipeline");
    manager
        .apply_transformers(TransformerLevel::Level1, &mut b.graph, &mut b.weights)
        .expect("level 1");
    assert_eq!((count(&b, "QuantizeLinear"), count(&b, "DequantizeLinear")), (1, 1));
}

#[test]
fn no_transformer_depends_on_the_cpu() {
    let kernels = registry();
    let options = PipelineOptions::default();
    let manager = manager(&options, &kernels).expect("the pipeline");
    for level in TransformerLevel::ALL {
        for name in manager.names(level) {
            assert!(
                !["QDQS8ToU8Transformer", "Avx2WeightS8ToU8Transformer", "NchwcTransformer"]
                    .contains(&name),
                "{name} at {level:?}"
            );
        }
    }
}
