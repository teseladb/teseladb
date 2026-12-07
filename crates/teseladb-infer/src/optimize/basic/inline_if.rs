// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! The inlining of the branch of an `If` (026 FR-126), from the original's `Graph::InlineIfSubgraph`, which constant
//! folding calls when the condition of an `If` is a constant.
//!
//! The nodes of the branch move into the graph that holds the `If`. A value the branch writes keeps its name when the
//! graph has no value of that name and takes a fresh one otherwise; the subgraphs of the moved nodes that read it by
//! name read the new name. A value the branch reads from outside is the graph's value of that name. Each output of the
//! branch becomes the output of the `If` in its place: the node of the branch that writes it writes the output of the
//! `If`, and an output the branch does not write with a node (a weight of the branch, a value from outside, or a value
//! that is already another output) goes through an Identity node. The weights of the branch become weights of the graph,
//! with their tensors in the same table.

use std::collections::BTreeMap;

use crate::model::{AttrValue, Graph, Initializer, Node};
use crate::optimize::graph_edit::{Editor, update_implicit_input_name};

/// Operator of the node an output of the branch that no node of it writes goes through.
const IDENTITY: &str = "Identity";
/// Opset version of that node.
const IDENTITY_VERSION: i64 = 13;

/// The values of `branch` its nodes write and its weights.
fn written(branch: &Graph) -> Vec<u32> {
    let mut values: Vec<u32> = branch.initializers.iter().map(|i| i.value).collect();
    values.extend(branch.inputs.iter().copied());
    for node in &branch.nodes {
        values.extend(node.outputs.iter().flatten().copied());
    }
    values
}

/// Replaces node `index`, an `If`, by the nodes of its branch of `condition`; whether it did. It does not when the
/// branch is missing or has inputs. A value the branch reads from a scope around the graph, which the graph itself did
/// not read, becomes a value of the graph read by name, as in any subgraph.
pub(crate) fn inline_if_subgraph(graph: &mut Editor, index: usize, condition: bool) -> bool {
    let name = if condition { "then_branch" } else { "else_branch" };
    let taken = graph.node(index).and_then(|node| match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Graph(branch)) => Some((node, branch)),
        _ => None,
    });
    let Some((node, branch)) = taken else { return false };
    if !branch.inputs.is_empty() || branch.outputs.len() != node.outputs.len() {
        return false;
    }
    let branch = branch.clone();
    let if_outputs = node.outputs.clone();
    let written = written(&branch);
    // The values of the branch by their value in the graph, and the outputs of the branch a node of it writes.
    let mut map: BTreeMap<u32, u32> = BTreeMap::new();
    let mut by_node: BTreeMap<u32, u32> = BTreeMap::new();
    for (k, &out) in branch.outputs.iter().enumerate() {
        let node_writes = branch.nodes.iter().any(|n| n.outputs.contains(&Some(out)));
        if let (true, Some(target)) = (node_writes, if_outputs[k])
            && !by_node.contains_key(&out)
        {
            by_node.insert(out, target);
        }
    }
    for (id, value) in branch.values.iter().enumerate() {
        let id = u32::try_from(id).unwrap_or(u32::MAX);
        if let Some(&target) = by_node.get(&id) {
            map.insert(id, target);
        } else if written.contains(&id) {
            let new = graph.add_value(&value.name, value.ty.clone());
            map.insert(id, new);
        } else if let Some(outer) = graph.value_id(&value.name) {
            map.insert(id, outer);
        } else if branch.nodes.iter().any(|n| n.inputs.contains(&Some(id)))
            || branch.outputs.contains(&id)
        {
            // A value of a scope around the graph, which the graph only read through the If's branch (one of the If's
            // implicit inputs in the original): the moved nodes read it by name from the graph now.
            let outer = graph.add_value(&value.name, value.ty.clone());
            map.insert(id, outer);
        }
    }
    let renames: Vec<(String, String)> = map
        .iter()
        .filter(|(id, _)| written.contains(id))
        .map(|(&id, &new)| {
            (branch.values[id as usize].name.clone(), graph.value_name(new).to_string())
        })
        .filter(|(old, new)| old != new)
        .collect();
    let at = |v: Option<u32>| v.and_then(|v| map.get(&v).copied());
    for mut moved in branch.nodes {
        moved.inputs = moved.inputs.iter().map(|&v| at(v)).collect();
        moved.outputs = moved.outputs.iter().map(|&v| at(v)).collect();
        for (old, new) in &renames {
            update_implicit_input_name(&mut moved, old, new);
        }
        moved.name = graph.generate_node_name(&moved.name);
        graph.add_node(moved);
    }
    // Every weight of the branch is a value it writes, so `map` holds it.
    let weights: Vec<Initializer> = branch
        .initializers
        .iter()
        .filter_map(|init| {
            at(Some(init.value)).map(|value| Initializer { value, tensor: init.tensor })
        })
        .collect();
    graph.initializers.extend(weights);
    for (k, &out) in branch.outputs.iter().enumerate() {
        let Some(target) = if_outputs[k] else { continue };
        if by_node.get(&out) == Some(&target) {
            continue;
        }
        let identity = Node {
            name: graph.generate_node_name(&format!("{}_{IDENTITY}", graph.value_name(target))),
            domain: String::new(),
            op_type: IDENTITY.to_string(),
            overload: String::new(),
            version: IDENTITY_VERSION,
            inputs: vec![at(Some(out))],
            outputs: vec![Some(target)],
            attributes: Vec::new(),
        };
        graph.add_node(identity);
    }
    graph.remove_node(index);
    true
}
