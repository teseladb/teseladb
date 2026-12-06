//! Edits of the graph the importer makes around the steps of the executor's crate.
//!
//! - [`infer_types`], the inference of step 5: a declared shape the inference contradicts is replaced by the inferred
//!   one with a warning, as the original does when it resolves a graph whose declared shape it cannot merge, so that
//!   the file written passes the strict check of load (`plan::validate`), which redoes the inference and refuses a type
//!   it does not give. An element type the inference contradicts is still refused, with the node.
//! - [`keep_output`], the graph with only the output the descriptor reads: the other outputs, the nodes only they
//!   need and the weights nothing reads go away.
//! - [`compact_weights`], the table of weights with only those the graph refers to, in the order they had.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_infer::model::{AttrValue, Graph, Model, TensorValue, ValueType, Weight};
use teseladb_infer::shape::{InferenceError, infer_model, infer_model_with_symbols};
use teseladb_infer::tensor::{Dim, SymbolicShape};

/// Infers the types and shapes of every value of a model; gives the model with them and a warning for each declared
/// shape the inference replaced.
///
/// # Errors
///
/// [`InferenceError`] for a node whose inference fails or whose inferred element type is not the declared one.
pub fn infer_types(
    model: &Model,
    weights: &[Weight<'_>],
) -> Result<(Model, Vec<String>), InferenceError> {
    let mut cleared = model.clone();
    clear_types(&mut cleared.graph);
    let inferred = infer_model(&cleared, weights)?;
    let mut resolved = model.clone();
    let mut warnings = Vec::new();
    resolve(&model.graph, &inferred.graph, &mut resolved.graph, &mut warnings);
    Ok((infer_model(&resolved, weights)?, warnings))
}

/// The types the original's quantization tool reads before it quantizes: the format's tool infers the file with its
/// symbol table and without data propagation (`infer_shapes_path`), from the types the file declares. Each value that
/// is neither an input nor a weight starts from the type `file` declares for its name, when it fits the type `model`
/// has, and from none otherwise.
///
/// # Errors
///
/// [`InferenceError`] as [`infer_types`].
pub fn infer_file_types(
    model: &Model,
    file: &Graph,
    weights: &[Weight<'_>],
) -> Result<Model, InferenceError> {
    let declared: BTreeMap<&str, &ValueType> =
        file.values.iter().filter_map(|v| v.ty.as_ref().map(|t| (v.name.as_str(), t))).collect();
    let kept: BTreeSet<u32> = model
        .graph
        .inputs
        .iter()
        .copied()
        .chain(model.graph.initializers.iter().map(|i| i.value))
        .collect();
    let mut start = model.clone();
    for (id, value) in start.graph.values.iter_mut().enumerate() {
        if kept.contains(&(id as u32)) {
            continue;
        }
        let from_file = declared
            .get(value.name.as_str())
            .copied()
            .filter(|d| value.ty.as_ref().is_none_or(|t| t.dtype == d.dtype && compatible(t, d)));
        value.ty = from_file.cloned();
    }
    infer_model_with_symbols(&start, weights)
}

/// Forgets the declared type of every value that is neither an input nor a weight, in a graph and its subgraphs.
fn clear_types(graph: &mut Graph) {
    let kept: BTreeSet<u32> =
        graph.inputs.iter().copied().chain(graph.initializers.iter().map(|i| i.value)).collect();
    for (id, value) in graph.values.iter_mut().enumerate() {
        if !kept.contains(&(id as u32)) {
            value.ty = None;
        }
    }
    for sub in subgraphs_mut(graph) {
        clear_types(sub);
    }
}

fn subgraphs_mut(graph: &mut Graph) -> impl Iterator<Item = &mut Graph> {
    graph.nodes.iter_mut().flat_map(|n| n.attributes.iter_mut()).flat_map(|a| match &mut a.value {
        AttrValue::Graph(g) => std::slice::from_mut(g).iter_mut(),
        AttrValue::Graphs(gs) => gs.iter_mut(),
        _ => [].iter_mut(),
    })
}

/// The type each value keeps: the declared one when the inference agrees with it or gives nothing, the inferred one
/// when they disagree on the shape.
fn resolve(declared: &Graph, inferred: &Graph, out: &mut Graph, warnings: &mut Vec<String>) {
    for ((d, i), o) in declared.values.iter().zip(&inferred.values).zip(out.values.iter_mut()) {
        if let (Some(dt), Some(it)) = (&d.ty, &i.ty)
            && dt.dtype == it.dtype
            && !compatible(dt, it)
        {
            warnings.push(format!(
                "value '{}': the declared shape {} is replaced by the inferred {}",
                d.name,
                shape_text(dt.shape.as_ref()),
                shape_text(it.shape.as_ref())
            ));
            o.ty = Some(it.clone());
        }
    }
    let subs: Vec<(&Graph, &Graph)> = declared
        .nodes
        .iter()
        .zip(&inferred.nodes)
        .flat_map(|(d, i)| d.subgraphs().zip(i.subgraphs()))
        .collect();
    for ((d, i), o) in subs.into_iter().zip(subgraphs_mut(out)) {
        resolve(d, i, o, warnings);
    }
}

/// Whether two shapes of one element type can be merged: the same rank, and the same size where both are fixed.
fn compatible(a: &ValueType, b: &ValueType) -> bool {
    let (Some(a), Some(b)) = (&a.shape, &b.shape) else { return true };
    a.rank() == b.rank()
        && a.dims().iter().zip(b.dims()).all(|pair| match pair {
            (Dim::Value(x), Dim::Value(y)) => x == y,
            _ => true,
        })
}

fn shape_text(shape: Option<&SymbolicShape>) -> String {
    let Some(shape) = shape else { return "of unknown rank".to_string() };
    let dims: Vec<String> = shape
        .dims()
        .iter()
        .map(|d| match d {
            Dim::Value(v) => v.to_string(),
            Dim::Param(p) => p.clone(),
            Dim::Unknown => "?".to_string(),
        })
        .collect();
    format!("[{}]", dims.join(", "))
}

/// The names a graph and its subgraphs read.
fn names_read(graph: &Graph, out: &mut BTreeSet<String>) {
    let name = |id: u32| graph.value(id).map(|v| v.name.clone());
    for node in &graph.nodes {
        out.extend(node.inputs.iter().flatten().filter_map(|&id| name(id)));
        for sub in node.subgraphs() {
            names_read(sub, out);
            out.extend(sub.outputs.iter().filter_map(|&id| sub.value(id).map(|v| v.name.clone())));
        }
    }
}

/// The model with only `output` among the outputs of its main graph, without the nodes and weights only the others
/// needed. The caller checks that the graph has the output.
#[must_use]
pub fn keep_output(model: &Model, output: &str) -> Model {
    let mut graph = model.graph.clone();
    let values = graph.values.clone();
    graph.outputs.retain(|&id| values.get(id as usize).is_some_and(|v| v.name == output));
    loop {
        let mut read = BTreeSet::new();
        names_read(&graph, &mut read);
        read.extend(graph.outputs.iter().filter_map(|&id| graph.value(id)).map(|v| v.name.clone()));
        let before = graph.nodes.len();
        let values = graph.values.clone();
        let inputs = graph.inputs.clone();
        let live = |id: &Option<u32>| {
            id.and_then(|id| values.get(id as usize)).is_some_and(|v| read.contains(&v.name))
        };
        graph.nodes.retain(|n| n.outputs.iter().any(live));
        graph.initializers.retain(|i| live(&Some(i.value)) || inputs.contains(&i.value));
        if graph.nodes.len() == before {
            break;
        }
    }
    Model { graph, ..model.clone() }
}

/// The model and the table of weights with only the tensors its graphs refer to, in the order of their index.
#[must_use]
pub fn compact_weights<'a>(model: &Model, weights: &[Weight<'a>]) -> (Model, Vec<Weight<'a>>) {
    let mut used = BTreeSet::new();
    tensors_used(&model.graph, &mut used);
    let remap: BTreeMap<u32, u32> =
        used.iter().enumerate().map(|(new, &old)| (old, new as u32)).collect();
    let table = used.iter().filter_map(|&old| weights.get(old as usize).cloned()).collect();
    let mut model = model.clone();
    renumber(&mut model.graph, &remap);
    (model, table)
}

fn tensors_used(graph: &Graph, out: &mut BTreeSet<u32>) {
    out.extend(graph.initializers.iter().map(|i| i.tensor));
    for node in &graph.nodes {
        for a in &node.attributes {
            match &a.value {
                AttrValue::Tensor(TensorValue::Table(t)) => {
                    out.insert(*t);
                }
                AttrValue::Tensors(ts) => out.extend(ts.iter().filter_map(|t| match t {
                    TensorValue::Table(t) => Some(*t),
                    TensorValue::Inline { .. } => None,
                })),
                _ => {}
            }
        }
        for sub in node.subgraphs() {
            tensors_used(sub, out);
        }
    }
}

fn renumber(graph: &mut Graph, remap: &BTreeMap<u32, u32>) {
    let new = |t: &mut u32| {
        if let Some(&n) = remap.get(t) {
            *t = n;
        }
    };
    for i in &mut graph.initializers {
        new(&mut i.tensor);
    }
    for node in &mut graph.nodes {
        for a in &mut node.attributes {
            match &mut a.value {
                AttrValue::Tensor(TensorValue::Table(t)) => new(t),
                AttrValue::Tensors(ts) => {
                    for t in ts {
                        if let TensorValue::Table(t) = t {
                            new(t);
                        }
                    }
                }
                AttrValue::Graph(g) => renumber(g, remap),
                AttrValue::Graphs(gs) => {
                    for g in gs {
                        renumber(g, remap);
                    }
                }
                _ => {}
            }
        }
    }
}
