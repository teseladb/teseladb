// Origin: 36953e069849339228c11002034a8a356fa042a8a7891be53f051fa19927d6f7
// Origin: 9d81a4b299ec562218d85368caace506946703c794171ed98dea12205d7fd269
// Origin: 935c3b32fa46fdb644d3806e61df23cfd9af66df6bcf4f01f5527e50ddb1de3f
// Origin: 9ccce4f3886aba82b697f477b02fbd0f91ddc2a29f0b042bad0499be0f29c5d6
// Origin: 76068636adb2a89532b74b83bc84130e10cb6fdce05fb3904fa90d6fd5d16771
//! Graph transformers and rewrite rules (026 FR-126), from the original's graph transformer, its rewrite rule and its
//! rule-based transformer.
//!
//! A [`GraphTransformer`] rewrites a graph and says whether it changed it; [`apply_transformer`] gives it the graph and
//! resolves the graph again when it changed. A [`RewriteRule`] is a local rewrite of one node: a condition and a body.
//! [`RuleBasedTransformer`] walks the nodes in topological order and, on each, runs the rules of its operator, then
//! the rules of every operator, and then itself on the node's subgraphs, stopping at the first rule that removes the
//! node. The original also keeps a rule from running on nodes assigned to another provider; the executor has the CPU
//! alone, so every rule runs on every node.

use std::collections::BTreeMap;

use super::OptimizeError;
use super::graph_edit::Editor;
use crate::model::{AttrValue, Graph, Node, Weight};
use crate::shape::add_default_attributes;

/// What a rule did to the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleEffect {
    /// Nothing.
    None,
    /// It changed the node it ran on.
    UpdatedCurrentNode,
    /// It removed the node it ran on.
    RemovedCurrentNode,
    /// It changed other nodes.
    ModifiedRestOfGraph,
}

/// A rewrite of one node: when the condition holds on a node, the body runs on it.
pub trait RewriteRule {
    /// The name of the rule.
    fn name(&self) -> &str;

    /// The operators the rule runs on; none for every operator.
    fn target_op_types(&self) -> &[&str];

    /// Whether the rule applies to node `node`, which is `n`.
    fn satisfy_condition(
        &self,
        graph: &Editor,
        weights: &[Weight<'_>],
        node: usize,
        n: &Node,
    ) -> bool;

    /// The rewrite of node `node`.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when the rewrite cannot be done.
    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError>;

    /// The body when the condition holds, as the original's `CheckConditionAndApply`; nothing on a node an earlier
    /// rule removed.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] of the body.
    fn check_condition_and_apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(n) = graph.node(node) else { return Ok(RuleEffect::None) };
        if self.satisfy_condition(graph, weights, node, n) {
            self.apply(graph, weights, node)
        } else {
            Ok(RuleEffect::None)
        }
    }
}

/// A rewrite of a whole graph.
pub trait GraphTransformer {
    /// The name of the transformer.
    fn name(&self) -> &str;

    /// Whether a manager runs it on the first step of a level only, as the original's `ShouldOnlyApplyOnce`.
    fn should_only_apply_once(&self) -> bool {
        false
    }

    /// Rewrites `graph`, a main graph at `level` 0 and a subgraph deeper; whether it changed it.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when a rewrite cannot be done.
    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError>;
}

/// Runs a transformer on a graph and resolves the graph when it changed it, as the original's
/// `GraphTransformer::Apply`: the nodes get the defaults of their schemas for the attributes they leave out. Whether
/// it changed it.
///
/// # Errors
///
/// [`OptimizeError`] of the transformer.
pub fn apply_transformer(
    transformer: &dyn GraphTransformer,
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
) -> Result<bool, OptimizeError> {
    let mut editor = Editor::new(std::mem::take(graph));
    let result = transformer.apply_impl(&mut editor, weights, 0);
    *graph = editor.into_graph();
    if matches!(result, Ok(true)) {
        add_default_attributes(graph);
    }
    result
}

/// Runs the transformers in order, again and again up to `steps` times while one of them changes the graph, as the
/// original's transformer manager: one that should apply once runs on the first step only. Whether any changed it.
///
/// # Errors
///
/// [`OptimizeError`] of a transformer.
pub fn apply_transformers(
    transformers: &[&dyn GraphTransformer],
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
    steps: usize,
) -> Result<bool, OptimizeError> {
    let mut any = false;
    for step in 0..steps {
        let mut changed = false;
        for t in transformers {
            if step > 0 && t.should_only_apply_once() {
                continue;
            }
            changed |= apply_transformer(*t, graph, weights)?;
        }
        any |= changed;
        if !changed {
            break;
        }
    }
    Ok(any)
}

/// Runs a transformer on the subgraphs of node `node`, as the original's `GraphTransformer::Recurse`; whether it
/// changed one.
///
/// # Errors
///
/// [`OptimizeError`] of the transformer.
pub fn recurse(
    transformer: &dyn GraphTransformer,
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    node: usize,
    level: usize,
) -> Result<bool, OptimizeError> {
    let constants = graph.constants_for_subgraphs();
    let Some(node) = graph.node_mut(node) else { return Ok(false) };
    let mut modified = false;
    for attr in &mut node.attributes {
        let subgraphs: Vec<&mut Graph> = match &mut attr.value {
            AttrValue::Graph(g) => vec![g],
            AttrValue::Graphs(gs) => gs.iter_mut().collect(),
            _ => continue,
        };
        for sub in subgraphs {
            let mut editor = Editor::with_outer_constants(std::mem::take(sub), constants.clone());
            let result = transformer.apply_impl(&mut editor, weights, level + 1);
            *sub = editor.into_graph();
            modified |= result?;
        }
    }
    Ok(modified)
}

/// A transformer that runs rewrite rules on every node, as the original's `RuleBasedGraphTransformer`.
pub struct RuleBasedTransformer {
    name: String,
    rules: Vec<Box<dyn RewriteRule>>,
    by_op_type: BTreeMap<String, Vec<usize>>,
    any_op_type: Vec<usize>,
}

impl RuleBasedTransformer {
    /// A transformer of no rules.
    #[must_use]
    pub fn new(name: &str) -> RuleBasedTransformer {
        RuleBasedTransformer {
            name: name.to_string(),
            rules: Vec::new(),
            by_op_type: BTreeMap::new(),
            any_op_type: Vec::new(),
        }
    }

    /// Adds a rule, for its operators or, with none, for every operator.
    pub fn register(&mut self, rule: Box<dyn RewriteRule>) {
        let index = self.rules.len();
        let targets = rule.target_op_types();
        if targets.is_empty() {
            self.any_op_type.push(index);
        } else {
            for op in targets {
                self.by_op_type.entry((*op).to_string()).or_default().push(index);
            }
        }
        self.rules.push(rule);
    }

    /// How many rules it has.
    #[must_use]
    pub fn rules_count(&self) -> usize {
        self.rules.len()
    }

    fn apply_rules(
        &self,
        rules: &[usize],
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
        effect: &mut RuleEffect,
    ) -> Result<(), OptimizeError> {
        for &r in rules {
            let result = self.rules[r].check_condition_and_apply(graph, weights, node)?;
            if result != RuleEffect::None {
                *effect = result;
            }
            if *effect == RuleEffect::RemovedCurrentNode {
                break;
            }
        }
        Ok(())
    }
}

impl GraphTransformer for RuleBasedTransformer {
    fn name(&self) -> &str {
        &self.name
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for index in graph.topological_order() {
            let Some(node) = graph.node(index) else { continue };
            let mut effect = RuleEffect::None;
            if let Some(rules) = self.by_op_type.get(&node.op_type) {
                self.apply_rules(rules, graph, weights, index, &mut effect)?;
            }
            if effect != RuleEffect::RemovedCurrentNode {
                self.apply_rules(&self.any_op_type, graph, weights, index, &mut effect)?;
            }
            modified |= effect != RuleEffect::None;
            if effect != RuleEffect::RemovedCurrentNode {
                modified |= recurse(self, graph, weights, index, level)?;
            }
        }
        Ok(modified)
    }
}
