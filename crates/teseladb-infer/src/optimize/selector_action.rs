// Origin: 7aaae7b7d9b330dfd8068737824509db60f1f329c951390a62b2351798c295bc
// Origin: ed8ddadfed3923b5e41a7bc1816a457af67bbcf7c1286c4acb6fe8dae8846c2c
// Origin: 7ed16fca9a30f9505dc19da309255fa36a3053b39c6d415ea93723551f9ce0f8
// Origin: fe9613e505b435de9c7c4ebdafad929f38d3f8f41c969942e7cec4af270fe9c4
// Origin: 22a5728f7a64ad79b26a29d4414de89694df08381f9d487c19d32d7b8a95753d
// Origin: 92c77f8151d1b5767df440f2f6c8b40d4a2c1e2303d6eee984decf4c2aeb6f85
//! Selectors and actions (026 FR-126), from the original's `selectors_actions`.
//!
//! A [`NodeSelector`] looks at a node and picks the group of nodes around it that an optimization rewrites
//! ([`NodesToOptimize`]: the nodes that feed the target, the target, and the nodes that read it). An [`Action`]
//! rewrites the group: it moves values between the nodes of the group and a node that replaces them, and removes the
//! nodes that no node outside the group reads. [`SelectorActionTransformer`] walks the nodes in topological order and,
//! on each, runs the first entry of its registry whose operator, version and selector match. The original's saving
//! of the selections for a later run in a reduced build has no counterpart: the executor optimizes once, at import.

use std::collections::BTreeSet;

use super::OptimizeError;
use super::graph_edit::{Editor, since_version};
use super::rule::{GraphTransformer, recurse};
use crate::model::{Attribute, Node, Weight};
use crate::onnx::normalize_domain;

/// Inputs or outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgType {
    /// Inputs.
    Input,
    /// Outputs.
    Output,
}

/// Where a node of a group is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeType {
    /// It feeds the target.
    Input,
    /// The target.
    Target,
    /// It reads the target.
    Output,
}

/// A node of a group, by where it is and its index there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeLocation {
    /// Where.
    pub kind: NodeType,
    /// Its index among the nodes of that kind.
    pub index: usize,
}

/// The nodes an optimization rewrites: those that feed the target, by input; the target; those that read it, by
/// output. The last input or output may be variadic, with zero or more nodes. A missing node is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodesToOptimize {
    /// Inputs, the variadic one counted once.
    pub num_inputs: usize,
    /// Outputs, the variadic one counted once.
    pub num_outputs: usize,
    variadic_input: bool,
    variadic_output: bool,
    num_variadic_inputs: usize,
    num_variadic_outputs: usize,
    nodes: Vec<Option<usize>>,
}

fn num_io_entries(variadic: bool, num: usize, num_variadic: usize) -> usize {
    if variadic { num + num_variadic.max(1) - 1 } else { num }
}

impl NodesToOptimize {
    /// The group of `inputs`, `target` and `outputs`; `num_input_defs` (`num_output_defs`) when the last input
    /// (output) is variadic: how many inputs the target has, the variadic one counted once.
    #[must_use]
    pub fn new(
        inputs: &[Option<usize>],
        target: usize,
        outputs: &[Option<usize>],
        num_input_defs: Option<usize>,
        num_output_defs: Option<usize>,
    ) -> NodesToOptimize {
        let variadic = |defs: Option<usize>, len: usize| {
            defs.map_or((len, false, 0), |n| (n, true, (len + 1).saturating_sub(n)))
        };
        let (num_inputs, variadic_input, num_variadic_inputs) =
            variadic(num_input_defs, inputs.len());
        let (num_outputs, variadic_output, num_variadic_outputs) =
            variadic(num_output_defs, outputs.len());
        let mut nodes = inputs.to_vec();
        nodes.push(Some(target));
        nodes.extend_from_slice(outputs);
        NodesToOptimize {
            num_inputs,
            num_outputs,
            variadic_input,
            variadic_output,
            num_variadic_inputs,
            num_variadic_outputs,
            nodes,
        }
    }

    /// The group with `node` after its outputs: no input or output, but removed with the group, as the original's
    /// selector appends a redundant Clip or Relu.
    #[must_use]
    pub fn with_trailing(mut self, node: usize) -> NodesToOptimize {
        self.nodes.push(Some(node));
        self
    }

    /// Whether the last input is variadic.
    #[must_use]
    pub fn has_variadic_input(&self) -> bool {
        self.variadic_input
    }

    /// Whether the last output is variadic.
    #[must_use]
    pub fn has_variadic_output(&self) -> bool {
        self.variadic_output
    }

    /// How many nodes feed the variadic input.
    #[must_use]
    pub fn num_variadic_inputs(&self) -> usize {
        self.num_variadic_inputs
    }

    /// How many nodes read the variadic output.
    #[must_use]
    pub fn num_variadic_outputs(&self) -> usize {
        self.num_variadic_outputs
    }

    fn num_input_entries(&self) -> usize {
        num_io_entries(self.variadic_input, self.num_inputs, self.num_variadic_inputs)
    }

    fn get(&self, index: usize) -> Option<usize> {
        self.nodes.get(index).copied().flatten()
    }

    /// The node that feeds input `index`.
    #[must_use]
    pub fn input(&self, index: usize) -> Option<usize> {
        self.get(index)
    }

    /// The target.
    #[must_use]
    pub fn target(&self) -> usize {
        self.get(self.num_input_entries()).unwrap_or(usize::MAX)
    }

    /// The node that reads output `index`.
    #[must_use]
    pub fn output(&self, index: usize) -> Option<usize> {
        self.get(self.num_input_entries() + 1 + index)
    }

    /// The nodes of the inputs `indices`, all those of the variadic one.
    #[must_use]
    pub fn inputs(&self, indices: &[usize]) -> Vec<Option<usize>> {
        let mut nodes = Vec::new();
        for &i in indices {
            if self.variadic_input && i + 1 == self.num_inputs {
                nodes.extend((0..self.num_variadic_inputs).map(|k| self.get(i + k)));
            } else {
                nodes.push(self.get(i));
            }
        }
        nodes
    }

    /// The nodes of the outputs `indices`, all those of the variadic one.
    #[must_use]
    pub fn outputs(&self, indices: &[usize]) -> Vec<Option<usize>> {
        let offset = self.num_input_entries() + 1;
        let mut nodes = Vec::new();
        for &i in indices {
            if self.variadic_output && i + 1 == self.num_outputs {
                nodes.extend((0..self.num_variadic_outputs).map(|k| self.get(offset + i + k)));
            } else {
                nodes.push(self.get(offset + i));
            }
        }
        nodes
    }

    /// The nodes at a location.
    #[must_use]
    pub fn nodes_at(&self, location: NodeLocation) -> Vec<Option<usize>> {
        match location.kind {
            NodeType::Input => self.inputs(&[location.index]),
            NodeType::Output => self.outputs(&[location.index]),
            NodeType::Target => vec![Some(self.target())],
        }
    }

    /// Every node of the group that is there.
    #[must_use]
    pub fn all_nodes(&self) -> Vec<usize> {
        self.nodes.iter().flatten().copied().collect()
    }
}

/// An input or an output of a node; `None` for all of them as a source, or for the end as a destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InOutDefSlot {
    /// Inputs or outputs.
    pub in_out: ArgType,
    /// Which.
    pub idx: Option<usize>,
}

/// A move of a value from a node of a group to the node that takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueMoveInfo {
    /// From.
    pub src_slot: InOutDefSlot,
    /// To.
    pub dest_slot: InOutDefSlot,
    /// Every value of the source, not only `src_slot.idx`.
    pub copy_all: bool,
    /// After the values of the destination, not at `dest_slot.idx`.
    pub append: bool,
    /// Skipped when the source node is missing.
    pub optional: bool,
    /// A missing source node gives a missing value.
    pub fill_optional_with_empty: bool,
}

/// A move of the values of a node of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeAndMoveInfo {
    /// The node.
    pub src_node: NodeLocation,
    /// The move.
    pub value_move_info: ValueMoveInfo,
}

/// Moves one value to a slot.
#[must_use]
pub fn move_to_slot(
    src_node: NodeLocation,
    src_direction: ArgType,
    src_slot: usize,
    dest_direction: ArgType,
    dest_slot: usize,
) -> NodeAndMoveInfo {
    NodeAndMoveInfo {
        src_node,
        value_move_info: ValueMoveInfo {
            src_slot: InOutDefSlot { in_out: src_direction, idx: Some(src_slot) },
            dest_slot: InOutDefSlot { in_out: dest_direction, idx: Some(dest_slot) },
            copy_all: false,
            append: false,
            optional: false,
            fill_optional_with_empty: false,
        },
    }
}

/// Moves one value after those of the destination.
#[must_use]
pub fn move_and_append(
    src_node: NodeLocation,
    src_direction: ArgType,
    src_slot: usize,
    dest_direction: ArgType,
    optional: bool,
    fill_optional_with_empty: bool,
) -> NodeAndMoveInfo {
    NodeAndMoveInfo {
        src_node,
        value_move_info: ValueMoveInfo {
            src_slot: InOutDefSlot { in_out: src_direction, idx: Some(src_slot) },
            dest_slot: InOutDefSlot { in_out: dest_direction, idx: None },
            copy_all: false,
            append: true,
            optional,
            fill_optional_with_empty,
        },
    }
}

/// Moves every input or every output, after those of the destination.
#[must_use]
pub fn move_all(src_node: NodeLocation, arg_type: ArgType, optional: bool) -> NodeAndMoveInfo {
    NodeAndMoveInfo {
        src_node,
        value_move_info: ValueMoveInfo {
            src_slot: InOutDefSlot { in_out: arg_type, idx: None },
            dest_slot: InOutDefSlot { in_out: arg_type, idx: None },
            copy_all: true,
            append: true,
            optional,
            fill_optional_with_empty: false,
        },
    }
}

fn defs(node: &Node, arg: ArgType) -> &Vec<Option<u32>> {
    match arg {
        ArgType::Input => &node.inputs,
        ArgType::Output => &node.outputs,
    }
}

fn defs_mut(node: &mut Node, arg: ArgType) -> &mut Vec<Option<u32>> {
    match arg {
        ArgType::Input => &mut node.inputs,
        ArgType::Output => &mut node.outputs,
    }
}

fn out_of_range() -> OptimizeError {
    OptimizeError::new("move of a value", "Index out of range")
}

/// Moves the value of `src` at `src_idx` to `dest`. The readers of a moved output read it from `dest` from then on,
/// as the original moves the edges: `src` no longer writes it.
fn move_one(
    graph: &mut Editor,
    info: &ValueMoveInfo,
    src: usize,
    src_idx: usize,
    dest: usize,
) -> Result<(), OptimizeError> {
    let src_node = graph.node(src).ok_or_else(out_of_range)?;
    let value = *defs(src_node, info.src_slot.in_out).get(src_idx).ok_or_else(out_of_range)?;
    let dest_node = graph.node_mut(dest).ok_or_else(out_of_range)?;
    let dest_defs = defs_mut(dest_node, info.dest_slot.in_out);
    if info.append {
        dest_defs.push(value);
    } else {
        let slot = info.dest_slot.idx.ok_or_else(out_of_range)?;
        if dest_defs.len() <= slot {
            dest_defs.resize(slot + 1, None);
        }
        dest_defs[slot] = value;
    }
    if info.src_slot.in_out == ArgType::Output && src != dest {
        let src_node = graph.node_mut(src).ok_or_else(out_of_range)?;
        src_node.outputs[src_idx] = None;
    }
    Ok(())
}

fn move_values(
    graph: &mut Editor,
    src: usize,
    dest: usize,
    info: &ValueMoveInfo,
) -> Result<(), OptimizeError> {
    if info.copy_all {
        let count = graph.node(src).map_or(0, |n| defs(n, info.src_slot.in_out).len());
        for i in 0..count {
            move_one(graph, info, src, i, dest)?;
        }
        Ok(())
    } else {
        let idx = info.src_slot.idx.ok_or_else(out_of_range)?;
        move_one(graph, info, src, idx, dest)
    }
}

/// Moves the values of the nodes of a group to `dest`, as the original's `MoveInputOutput`.
///
/// # Errors
///
/// [`OptimizeError`] for a move of a value outside its node, or from a node the group requires and lacks.
pub fn move_input_output(
    graph: &mut Editor,
    selected: &NodesToOptimize,
    dest: usize,
    moves: &[NodeAndMoveInfo],
) -> Result<(), OptimizeError> {
    for m in moves {
        for src in selected.nodes_at(m.src_node) {
            match src {
                Some(src) => move_values(graph, src, dest, &m.value_move_info)?,
                None if m.value_move_info.optional => {
                    if m.value_move_info.fill_optional_with_empty {
                        let node = graph.node_mut(dest).ok_or_else(out_of_range)?;
                        defs_mut(node, m.value_move_info.dest_slot.in_out).push(None);
                    }
                }
                None => {
                    return Err(OptimizeError::new(
                        "move of a value",
                        "a required node is missing",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// A rewrite of a group of nodes.
pub trait Action {
    /// Rewrites the group.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when the rewrite cannot be done.
    fn run(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
    ) -> Result<(), OptimizeError>;
}

/// Several actions, one after the other.
pub struct MultiAction(pub Vec<Box<dyn Action>>);

impl Action for MultiAction {
    fn run(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
    ) -> Result<(), OptimizeError> {
        self.0.iter().try_for_each(|a| a.run(graph, weights, selected))
    }
}

/// Removes the nodes of the group that only nodes of the group read; the target too, unless `preserve_target`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoveNodes {
    /// Keep the target.
    pub preserve_target: bool,
}

impl Action for RemoveNodes {
    fn run(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
    ) -> Result<(), OptimizeError> {
        let ignore = self.preserve_target.then(|| selected.target());
        safely_remove_nodes(graph, &selected.all_nodes(), ignore);
        Ok(())
    }
}

/// Removes each of `nodes` whose readers are all among `nodes`, as the original's `SafelyRemoveNodes`. A node that
/// writes a graph output is the optimizer's to handle: it is not looked at here, as in the original.
fn safely_remove_nodes(graph: &mut Editor, nodes: &[usize], ignore: Option<usize>) {
    let set: BTreeSet<usize> = nodes.iter().copied().collect();
    for &n in nodes {
        if Some(n) == ignore {
            continue;
        }
        if graph.output_edges(n).iter().all(|e| set.contains(&e.dst)) {
            graph.remove_node(n);
        }
    }
}

/// The values a merge moves into the target, as the original's `MergeIntoTarget`.
pub trait MergeIntoTarget {
    /// The moves.
    fn value_moves(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<NodeAndMoveInfo>;
}

/// A merge into the target of a fixed list of moves.
pub struct MergeIntoTargetFixed {
    moves: Vec<NodeAndMoveInfo>,
}

impl MergeIntoTargetFixed {
    /// The merge of `moves`.
    #[must_use]
    pub fn new(moves: Vec<NodeAndMoveInfo>) -> MergeIntoTargetFixed {
        MergeIntoTargetFixed { moves }
    }
}

impl MergeIntoTarget for MergeIntoTargetFixed {
    fn value_moves(&self, _: &Editor, _: &NodesToOptimize) -> Vec<NodeAndMoveInfo> {
        self.moves.clone()
    }
}

/// The action of a merge: the values move into the target and the other nodes of the group go.
pub struct Merge<T>(pub T);

impl<T: MergeIntoTarget> Action for Merge<T> {
    fn run(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
    ) -> Result<(), OptimizeError> {
        let moves = self.0.value_moves(graph, selected);
        move_input_output(graph, selected, selected.target(), &moves)?;
        RemoveNodes { preserve_target: true }.run(graph, weights, selected)
    }
}

/// The node that replaces a group, as the original's `ReplaceWithNew`.
pub trait ReplaceWithNew {
    /// Its operator.
    fn op_type(&self, graph: &Editor, selected: &NodesToOptimize) -> String;
    /// Its domain.
    fn domain(&self, graph: &Editor, selected: &NodesToOptimize) -> String;
    /// The attributes it has besides those of the target.
    fn extra_attributes(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<Attribute>;
    /// The values it takes.
    fn value_moves(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<NodeAndMoveInfo>;
    /// A change to the new node once it has its values.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when the change cannot be done.
    fn process_new_node(
        &self,
        _graph: &mut Editor,
        _weights: &mut Vec<Weight<'_>>,
        _selected: &NodesToOptimize,
        _node: usize,
    ) -> Result<(), OptimizeError> {
        Ok(())
    }
}

/// A replacement of a fixed operator, attributes and moves.
pub struct ReplaceWithNewFixed {
    domain: String,
    op_type: String,
    moves: Vec<NodeAndMoveInfo>,
    extra: Vec<Attribute>,
}

impl ReplaceWithNewFixed {
    /// The replacement by `op_type` of `domain`, with `moves`.
    #[must_use]
    pub fn new(domain: &str, op_type: &str, moves: Vec<NodeAndMoveInfo>) -> ReplaceWithNewFixed {
        ReplaceWithNewFixed {
            domain: domain.to_string(),
            op_type: op_type.to_string(),
            moves,
            extra: Vec::new(),
        }
    }

    /// The same with attributes besides those of the target.
    #[must_use]
    pub fn with_attributes(mut self, extra: Vec<Attribute>) -> ReplaceWithNewFixed {
        self.extra = extra;
        self
    }
}

impl ReplaceWithNew for ReplaceWithNewFixed {
    fn op_type(&self, _: &Editor, _: &NodesToOptimize) -> String {
        self.op_type.clone()
    }
    fn domain(&self, _: &Editor, _: &NodesToOptimize) -> String {
        self.domain.clone()
    }
    fn extra_attributes(&self, _: &Editor, _: &NodesToOptimize) -> Vec<Attribute> {
        self.extra.clone()
    }
    fn value_moves(&self, _: &Editor, _: &NodesToOptimize) -> Vec<NodeAndMoveInfo> {
        self.moves.clone()
    }
}

/// The action of a replacement: a new node takes the name and attributes of the target and the values of the moves,
/// and the nodes of the group go.
pub struct Replace<T>(pub T);

/// The opset version a new node of `domain` takes: that of a node of the graph of the same domain, or 1.
fn domain_version(graph: &Editor, domain: &str) -> i64 {
    graph
        .node_indices()
        .into_iter()
        .filter_map(|i| graph.node(i))
        .find(|n| normalize_domain(&n.domain) == normalize_domain(domain))
        .map_or(1, |n| n.version)
}

impl<T: ReplaceWithNew> Action for Replace<T> {
    fn run(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
    ) -> Result<(), OptimizeError> {
        let target = graph.node(selected.target()).ok_or_else(out_of_range)?;
        let mut attributes = target.attributes.clone();
        for extra in self.0.extra_attributes(graph, selected) {
            match attributes.iter_mut().find(|a| a.name == extra.name) {
                Some(a) => *a = extra,
                None => attributes.push(extra),
            }
        }
        let domain = normalize_domain(&self.0.domain(graph, selected)).to_string();
        let node = Node {
            name: target.name.clone(),
            op_type: self.0.op_type(graph, selected),
            version: domain_version(graph, &domain),
            domain,
            overload: String::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            attributes,
        };
        let replacement = graph.add_node(node);
        let moves = self.0.value_moves(graph, selected);
        move_input_output(graph, selected, replacement, &moves)?;
        self.0.process_new_node(graph, weights, selected, replacement)?;
        RemoveNodes { preserve_target: false }.run(graph, weights, selected)
    }
}

/// Picks the group of nodes an optimization rewrites around a node.
pub trait NodeSelector {
    /// The group around node `node`, if it has one.
    fn select(
        &self,
        graph: &Editor,
        weights: &[Weight<'_>],
        node: usize,
    ) -> Option<NodesToOptimize>;
}

/// An operator with its domain and the versions of its schema an entry matches; none for every version.
pub type OpVersions<'s> = (&'s str, &'s str, &'s [i64]);

/// An entry of a registry: a name, the operators it matches, its selector and its action.
pub struct Entry {
    /// The name.
    pub name: String,
    /// Operator, domain and versions.
    pub ops_and_versions: Vec<(String, String, Vec<i64>)>,
    /// The selector.
    pub selector: Option<Box<dyn NodeSelector>>,
    /// The action.
    pub action: Box<dyn Action>,
}

/// The selectors and actions of a transformer, as the original's `SelectorActionRegistry`.
#[derive(Default)]
pub struct SelectorActionRegistry {
    entries: Vec<Entry>,
}

impl SelectorActionRegistry {
    /// Adds an entry of a selector and an action for the operators of `ops_and_versions`.
    pub fn register(
        &mut self,
        name: &str,
        ops_and_versions: &[OpVersions<'_>],
        selector: Box<dyn NodeSelector>,
        action: Box<dyn Action>,
    ) {
        self.entries.push(Entry {
            name: name.to_string(),
            ops_and_versions: ops_and_versions
                .iter()
                .map(|(op, domain, versions)| {
                    ((*op).to_string(), normalize_domain(domain).to_string(), versions.to_vec())
                })
                .collect(),
            selector: Some(selector),
            action,
        });
    }

    /// Adds an action with no selector.
    pub fn register_action(&mut self, name: &str, action: Box<dyn Action>) {
        self.entries.push(Entry {
            name: name.to_string(),
            ops_and_versions: Vec::new(),
            selector: None,
            action,
        });
    }

    /// The entry of a name.
    #[must_use]
    pub fn look_up(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// The entries of an operator of a domain, in the order they were added.
    #[must_use]
    pub fn look_up_by_op_type_and_domain(&self, op_type: &str, domain: &str) -> Vec<&Entry> {
        let domain = normalize_domain(domain);
        self.entries
            .iter()
            .filter(|e| e.ops_and_versions.iter().any(|(o, d, _)| o == op_type && d == domain))
            .collect()
    }
}

/// A transformer of selectors and actions, as the original's `SelectorActionTransformer`.
pub struct SelectorActionTransformer {
    name: String,
    registry: SelectorActionRegistry,
}

impl SelectorActionTransformer {
    /// The transformer of a registry.
    #[must_use]
    pub fn new(name: &str, registry: SelectorActionRegistry) -> SelectorActionTransformer {
        SelectorActionTransformer { name: name.to_string(), registry }
    }

    fn match_and_process(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        index: usize,
    ) -> Result<bool, OptimizeError> {
        let Some(node) = graph.node(index) else { return Ok(false) };
        let version = since_version(node);
        let domain = normalize_domain(&node.domain);
        for entry in self.registry.look_up_by_op_type_and_domain(&node.op_type, domain) {
            let Some(selector) = &entry.selector else { continue };
            let versions = entry
                .ops_and_versions
                .iter()
                .find(|(o, d, _)| *o == node.op_type && d == domain)
                .map(|(_, _, v)| v.as_slice())
                .unwrap_or_default();
            if !versions.is_empty() && !version.is_some_and(|v| versions.contains(&v)) {
                continue;
            }
            let Some(selection) = selector.select(graph, weights, index) else { continue };
            entry.action.run(graph, weights, &selection)?;
            return Ok(true);
        }
        Ok(false)
    }
}

impl GraphTransformer for SelectorActionTransformer {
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
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            modified |= self.match_and_process(graph, weights, index)?;
        }
        Ok(modified)
    }
}
