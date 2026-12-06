// Origin: 6059dddb71329a526229a39889951149764e4b83a8b69fecc249399e97545763
// Origin: 191c356c017188d8f5ffdbbef178bb5448aaa04a124aef5533b6df15365e40f1
// Origin: 91b94f835988e1705ad6542750d6eb6611bb0f8bc1cde09b481525740f09ba9d
// Origin: 600be06915dba33a3667ed2cff5951def9dfc135317037a0f0afd5ecdb84a5d5
// Origin: 3a292e23c5b2e98d5902271e056446e8f73430469bb26ac81da48493cd5971c8
//! The optimization pipeline (026 FR-126), from the original's `graph_transformer_utils`, which lists the
//! transformers of each level in their order, and its `GraphTransformerManager`, which runs them.
//!
//! The levels are the original's first three, in its order. Of each level only the optimizers the inventory marks
//! translated take part: the out ones (free dimension overrides, space to depth, label encoder, the 2 and 4-bit
//! products, grouped query attention, the activation of a product for another device, the blocked and channel-last
//! layouts and the initializer fusion of level 4) are left out where the original registers them. Nothing here reads
//! the CPU: the original asks it whether a Q/DQ node may stay of signed 8 bits and whether the weights of 8-bit
//! products must turn unsigned, and here the graph keeps its signed nodes (the original's choice on a CPU that takes
//! them) and the node that prepares the model makes those weights unsigned where its CPU needs it
//! (`plan::cpu_adjust`), so the file is the same for every node.

use std::collections::{BTreeMap, BTreeSet};

use super::OptimizeError;
use super::basic::constant_folding::{ConstantFolding, FoldKernels};
use super::basic::elimination::{
    CastChainElimination, CastElimination, CommonSubexpressionElimination, ConstantSharing,
    EliminateDropout, EliminateIdentity, EliminateSlice, ExpandElimination, NoopElimination,
    PreShapeNodeElimination, UnsqueezeElimination,
};
use super::basic::fusion::{
    ConvAddFusion, ConvBNFusion, ConvMulFusion, DivMulFusion, FuseReluClip,
    GatherSliceToSplitFusion, GatherToSliceFusion, GemmSumFusion, GemmTransposeFusion,
    MatMulAddFusion, MatmulBNFusion, MatmulTransposeFusion, NotWhereFusion, PadFusion,
    ReshapeFusion,
};
use super::extended::{
    AttentionFusion, BiasGeluFusion, BiasSkipLayerNormFusion, BiasSoftmaxFusion,
    ConvActivationFusion, ConvAddActivationFusion, EmbedLayerNormFusion, FastGeluFusion,
    GeluApproximation, GeluFusion, GemmActivationFusion, LayerNormFusion, Level, MatMulScaleFusion,
    QuickGeluFusion, SimplifiedLayerNormFusion, SkipLayerNormFusion,
};
use super::qdq::{
    ClipQuantFusion, DoubleQdqPairsRemover, DynamicQuantizeMatMulFusion, EnsureUniqueDqForNodeUnit,
    MatMulIntegerToFloatFusion, QdqFinalCleanup, QdqPropagationTransformer,
    QdqSelectorActionTransformer, ReluQuantFusion, WeightBiasQuantization, WhereDummyDq,
};
use super::rule::{GraphTransformer, RewriteRule, RuleBasedTransformer, apply_transformers};
use super::transpose::TransposeOptimizer;
use crate::model::{Graph, Weight};

/// The original's default number of steps of a level, `max_num_graph_transformation_steps`.
pub const DEFAULT_STEPS: usize = 10;

/// Whether Q/DQ nodes may stay of signed 8 bits: fixed, so that no CPU decides the graph (FR-126).
pub const QDQ_IS_INT8_ALLOWED: bool = true;

/// A level of optimization, as the original's `TransformerLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TransformerLevel {
    /// The basic optimizers, of standard operators.
    Level1,
    /// The extended ones, of the original's own operators.
    Level2,
    /// The layout ones.
    Level3,
}

impl TransformerLevel {
    /// The levels, in the order they run.
    pub const ALL: [TransformerLevel; 3] =
        [TransformerLevel::Level1, TransformerLevel::Level2, TransformerLevel::Level3];

    /// The number of the level, as the original's cast to an integer.
    #[must_use]
    pub fn number(self) -> u32 {
        match self {
            TransformerLevel::Level1 => 1,
            TransformerLevel::Level2 => 2,
            TransformerLevel::Level3 => 3,
        }
    }
}

/// The session options the original's `GenerateTransformers` reads, each with its default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipelineOptions {
    /// `session.disable_quant_qdq`: no optimizer of Q/DQ nodes.
    pub disable_quant_qdq: bool,
    /// `session.enable_cast_chain_elimination`.
    pub enable_cast_chain_elimination: bool,
    /// `session.disable_double_qdq_remover`.
    pub disable_double_qdq_remover: bool,
    /// `session.disable_qdq_constant_folding`.
    pub disable_qdq_constant_folding: bool,
    /// `optimization.enable_gelu_approximation`, which changes results.
    pub enable_gelu_approximation: bool,
    /// `session.enable_quant_qdq_cleanup`.
    pub enable_quant_qdq_cleanup: bool,
    /// The rules and transformers to leave out, by name.
    pub disabled: BTreeSet<String>,
    /// The version of the standard domain the model imports, which the transpose optimizer reads as the original
    /// does; `None` takes the highest version of the graph's standard nodes, which a graph of contributed nodes alone
    /// has not.
    pub standard_opset: Option<i64>,
}

/// The name of the transformer of the rules of a level, as the original's `GenerateRuleBasedTransformerName`.
#[must_use]
pub fn rule_based_transformer_name(level: TransformerLevel) -> String {
    format!("Level{}_RuleBasedTransformer", level.number())
}

/// The rewrite rules of a level in the original's order, without those of `disabled`, as its
/// `GenerateRewriteRules`.
#[must_use]
pub fn rewrite_rules(
    level: TransformerLevel,
    disabled: &BTreeSet<String>,
    enable_cast_chain_elimination: bool,
) -> Vec<Box<dyn RewriteRule>> {
    let mut rules: Vec<Box<dyn RewriteRule>> = Vec::new();
    match level {
        TransformerLevel::Level1 => {
            rules.push(Box::new(EliminateIdentity));
            rules.push(Box::new(EliminateSlice));
            rules.push(Box::new(UnsqueezeElimination));
            rules.push(Box::new(EliminateDropout));
            rules.push(Box::new(ExpandElimination));
            rules.push(Box::new(CastElimination));
            if enable_cast_chain_elimination {
                rules.push(Box::new(CastChainElimination));
            }
            rules.push(Box::new(PreShapeNodeElimination));
            rules.push(Box::new(NoopElimination));
            rules.push(Box::new(DivMulFusion));
            rules.push(Box::new(FuseReluClip));
            rules.push(Box::new(GemmSumFusion));
            rules.push(Box::new(GemmTransposeFusion));
            rules.push(Box::new(NotWhereFusion));
            rules.push(Box::new(ConvAddFusion));
            rules.push(Box::new(ConvMulFusion));
            rules.push(Box::new(ConvBNFusion));
            rules.push(Box::new(PadFusion));
            rules.push(Box::new(MatmulBNFusion));
        }
        TransformerLevel::Level2 => {
            rules.push(Box::new(ClipQuantFusion));
            rules.push(Box::new(ReluQuantFusion));
            rules.push(Box::new(GemmTransposeFusion));
        }
        TransformerLevel::Level3 => {}
    }
    rules.retain(|r| !disabled.contains(r.name()));
    rules
}

/// The transformer of the rules of a level, or none when the level has no rule left, as the original's
/// `GenerateRuleBasedGraphTransformer`.
#[must_use]
pub fn rule_based_transformer(
    level: TransformerLevel,
    disabled: &BTreeSet<String>,
    enable_cast_chain_elimination: bool,
) -> Option<RuleBasedTransformer> {
    let rules = rewrite_rules(level, disabled, enable_cast_chain_elimination);
    if rules.is_empty() {
        return None;
    }
    let mut transformer = RuleBasedTransformer::new(&rule_based_transformer_name(level));
    for rule in rules {
        transformer.register(rule);
    }
    Some(transformer)
}

/// The transformers of a level in the original's order, without those of `options.disabled`, as its
/// `GenerateTransformers`; constant folding runs its nodes with `kernels`.
#[must_use]
pub fn transformers<'k>(
    level: TransformerLevel,
    options: &PipelineOptions,
    kernels: &'k dyn FoldKernels,
) -> Vec<Box<dyn GraphTransformer + 'k>> {
    let mut list = match level {
        TransformerLevel::Level1 => level1(options, kernels),
        TransformerLevel::Level2 => level2(options),
        TransformerLevel::Level3 => vec![Box::new(ConvAddActivationFusion::default()) as _],
    };
    list.retain(|t| !options.disabled.contains(t.name()));
    list
}

fn level1<'k>(
    options: &PipelineOptions,
    kernels: &'k dyn FoldKernels,
) -> Vec<Box<dyn GraphTransformer + 'k>> {
    let mut list: Vec<Box<dyn GraphTransformer + 'k>> = Vec::new();
    if let Some(rules) = rule_based_transformer(
        TransformerLevel::Level1,
        &options.disabled,
        options.enable_cast_chain_elimination,
    ) {
        list.push(Box::new(rules));
    }
    if !options.disable_double_qdq_remover {
        list.push(Box::new(DoubleQdqPairsRemover));
    }
    list.push(Box::new(ConstantSharing::default()));
    list.push(Box::new(CommonSubexpressionElimination));
    let skip_dequantize_linear = !options.disable_quant_qdq || options.disable_qdq_constant_folding;
    list.push(Box::new(ConstantFolding::new(kernels, skip_dequantize_linear)));
    list.push(Box::new(MatMulAddFusion::default()));
    list.push(Box::new(ReshapeFusion));
    list.push(Box::new(GeluFusion::new(Level::L1)));
    list.push(Box::new(LayerNormFusion::new(Level::L1)));
    if !options.disable_quant_qdq {
        list.push(Box::new(QdqPropagationTransformer));
        list.push(Box::new(WeightBiasQuantization));
        list.push(Box::new(EnsureUniqueDqForNodeUnit));
        list.push(Box::new(WhereDummyDq));
    }
    list.push(Box::new(TransposeOptimizer::basic().with_opset(options.standard_opset)));
    list
}

fn level2<'k>(options: &PipelineOptions) -> Vec<Box<dyn GraphTransformer + 'k>> {
    let mut list: Vec<Box<dyn GraphTransformer + 'k>> = Vec::new();
    if let Some(rules) = rule_based_transformer(
        TransformerLevel::Level2,
        &options.disabled,
        options.enable_cast_chain_elimination,
    ) {
        list.push(Box::new(rules));
    }
    list.push(Box::new(TransposeOptimizer::for_cpu().with_opset(options.standard_opset)));
    if !options.disable_quant_qdq {
        list.push(Box::new(QdqSelectorActionTransformer::new(QDQ_IS_INT8_ALLOWED)));
    }
    list.push(Box::new(GemmActivationFusion));
    list.push(Box::new(MatMulIntegerToFloatFusion));
    list.push(Box::new(DynamicQuantizeMatMulFusion));
    list.push(Box::new(ConvActivationFusion::default()));
    list.push(Box::new(GeluFusion::new(Level::L2)));
    list.push(Box::new(LayerNormFusion::new(Level::L2)));
    list.push(Box::new(SimplifiedLayerNormFusion));
    list.push(Box::new(AttentionFusion));
    list.push(Box::new(EmbedLayerNormFusion));
    list.push(Box::new(GatherSliceToSplitFusion));
    list.push(Box::new(GatherToSliceFusion));
    list.push(Box::new(MatmulTransposeFusion));
    list.push(Box::new(BiasGeluFusion));
    list.push(Box::new(MatMulAddFusion { preserve_attention_pattern: false }));
    list.push(Box::new(SkipLayerNormFusion));
    list.push(Box::new(BiasSkipLayerNormFusion));
    list.push(Box::new(FastGeluFusion));
    list.push(Box::new(QuickGeluFusion));
    if options.enable_gelu_approximation {
        list.push(Box::new(GeluApproximation));
    }
    list.push(Box::new(BiasSoftmaxFusion::default()));
    list.push(Box::new(MatMulScaleFusion::default()));
    list.push(Box::new(QdqFinalCleanup { enable_q_dq_cleanup: options.enable_quant_qdq_cleanup }));
    list
}

/// The transformers of each level and the steps a level runs at most, as the original's
/// `GraphTransformerManager`.
pub struct TransformerManager<'k> {
    steps: usize,
    levels: BTreeMap<TransformerLevel, Vec<Box<dyn GraphTransformer + 'k>>>,
    names: BTreeSet<(TransformerLevel, String)>,
}

impl<'k> TransformerManager<'k> {
    /// A manager of no transformers that runs each level up to `steps` times.
    #[must_use]
    pub fn new(steps: usize) -> TransformerManager<'k> {
        TransformerManager { steps, levels: BTreeMap::new(), names: BTreeSet::new() }
    }

    /// Adds a transformer to a level, after those it has.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when the level has a transformer of the same name, as the original's `Register`; the same
    /// name may be at another level.
    pub fn register(
        &mut self,
        transformer: Box<dyn GraphTransformer + 'k>,
        level: TransformerLevel,
    ) -> Result<(), OptimizeError> {
        let name = transformer.name().to_string();
        if !self.names.insert((level, name.clone())) {
            return Err(OptimizeError::new(
                "GraphTransformerManager",
                &format!("This transformer is already registered {name}"),
            ));
        }
        self.levels.entry(level).or_default().push(transformer);
        Ok(())
    }

    /// The names of the transformers of a level, in the order they run.
    #[must_use]
    pub fn names(&self, level: TransformerLevel) -> Vec<&str> {
        self.levels.get(&level).map(|l| l.iter().map(|t| t.name()).collect()).unwrap_or_default()
    }

    /// Runs the transformers of a level in order, again while one of them changes the graph and up to the steps of
    /// the manager, as the original's `ApplyTransformers`: one that should apply once runs on the first step only.
    /// Whether the graph changed.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] of a transformer.
    pub fn apply_transformers(
        &self,
        level: TransformerLevel,
        graph: &mut Graph,
        weights: &mut Vec<Weight<'_>>,
    ) -> Result<bool, OptimizeError> {
        let Some(transformers) = self.levels.get(&level) else { return Ok(false) };
        let transformers: Vec<&dyn GraphTransformer> =
            transformers.iter().map(|t| t.as_ref() as &dyn GraphTransformer).collect();
        apply_transformers(&transformers, graph, weights, self.steps)
    }
}

/// The manager of the whole pipeline: the transformers of each level for `options`, with constant folding on
/// `kernels`, and the original's default steps.
///
/// # Errors
///
/// [`OptimizeError`] when two transformers of a level have the same name.
pub fn manager<'k>(
    options: &PipelineOptions,
    kernels: &'k dyn FoldKernels,
) -> Result<TransformerManager<'k>, OptimizeError> {
    let mut manager = TransformerManager::new(DEFAULT_STEPS);
    for level in TransformerLevel::ALL {
        for transformer in transformers(level, options, kernels) {
            manager.register(transformer, level)?;
        }
    }
    Ok(manager)
}

/// Optimizes a graph with the whole pipeline: each level in order, as the original's session runs them when it
/// prepares a graph. Whether it changed the graph.
///
/// # Errors
///
/// [`OptimizeError`] of a transformer.
pub fn optimize(
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
    options: &PipelineOptions,
    kernels: &dyn FoldKernels,
) -> Result<bool, OptimizeError> {
    let manager = manager(options, kernels)?;
    let mut modified = false;
    for level in TransformerLevel::ALL {
        modified |= manager.apply_transformers(level, graph, weights)?;
    }
    Ok(modified)
}
