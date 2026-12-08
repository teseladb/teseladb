//! Malformed copies of a graph a fusion takes, one change each (a version, a reader, an attribute, a weight, an
//! input read from elsewhere or dropped, the type of an output, a node shared by two readers split in two), and the checks every fusion meets on them (026
//! FR-126, T374): a copy the fusion leaves unfused keeps every node and weight as it was, and a copy it fuses passes
//! the graph's checks, so no node reads a value the fusion removed and every graph output is still written.

use std::borrow::Cow;

use crate::model::{AttrValue, Graph, ValueType, Weight};
use crate::tensor::{DataType, SymbolicShape};

/// What builds a graph and its weights.
pub(crate) type Build = Box<dyn Fn() -> (Graph, Vec<Weight<'static>>)>;

/// One change to a graph.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Mutation {
    /// The node takes version 3 of its operator, which none of the fusions accepts.
    Version(usize),
    /// A new `Identity` node reads the node's first output, which becomes a graph output.
    ExtraReader(usize),
    /// The node's attribute changes its value.
    Attribute(usize, usize),
    /// Every element of the weight changes its value.
    WeightData(usize),
    /// The weight takes another shape with the same elements.
    WeightShape(usize),
    /// Input `k` of the node reads a new graph input of the type of the value it read.
    Detach(usize, usize),
    /// The node loses its last input.
    DropInput(usize),
    /// The node's first output takes type `f64`, which none of the fusions takes.
    Retype(usize),
    /// The node's first output takes type `bool`, which none of the arithmetic of the fusions takes.
    RetypeBool(usize),
    /// The node's first output also becomes a graph output, with no new reader.
    Expose(usize),
    /// A copy of the node, placed after it, writes new values, and input `k` of node `r`, which read the node's first
    /// output, reads the copy's: a path that met the node from two readers meets two nodes of the same operator.
    Twin(usize, usize, usize),
}

/// The twin mutations of a graph: one per reader of a first output that several inputs read.
fn twins(g: &Graph) -> Vec<Mutation> {
    let mut out = Vec::new();
    for (n, node) in g.nodes.iter().enumerate() {
        let Some(output) = node.outputs.first().copied().flatten() else { continue };
        let readers: Vec<(usize, usize)> = g
            .nodes
            .iter()
            .enumerate()
            .flat_map(|(r, reader)| {
                reader
                    .inputs
                    .iter()
                    .enumerate()
                    .filter_map(move |(k, input)| (*input == Some(output)).then_some((r, k)))
            })
            .collect();
        if readers.len() >= 2 {
            out.extend(readers.into_iter().map(|(r, k)| Mutation::Twin(n, r, k)));
        }
    }
    out
}

/// Every mutation of a graph.
pub(crate) fn mutations(g: &Graph) -> Vec<Mutation> {
    let mut out = Vec::new();
    for (n, node) in g.nodes.iter().enumerate() {
        out.push(Mutation::Version(n));
        if let Some(output) = node.outputs.first().copied().flatten() {
            out.push(Mutation::ExtraReader(n));
            if !g.outputs.contains(&output) {
                out.push(Mutation::Expose(n));
            }
            let dtype = g.values[output as usize].ty.as_ref().map(|t| t.dtype);
            if dtype.is_some_and(|t| t != DataType::F64) {
                out.push(Mutation::Retype(n));
            }
            if dtype.is_some_and(|t| t != DataType::Bool) {
                out.push(Mutation::RetypeBool(n));
            }
        }
        for a in 0..node.attributes.len() {
            out.push(Mutation::Attribute(n, a));
        }
        for (k, input) in node.inputs.iter().enumerate() {
            if input.is_some() {
                out.push(Mutation::Detach(n, k));
            }
        }
        if !node.inputs.is_empty() {
            out.push(Mutation::DropInput(n));
        }
    }
    for i in 0..g.initializers.len() {
        out.push(Mutation::WeightData(i));
        out.push(Mutation::WeightShape(i));
    }
    out.extend(twins(g));
    out
}

/// A value of an attribute that differs from the one it has; `None` for one of a kind no fusion reads.
fn changed(value: &AttrValue) -> Option<AttrValue> {
    Some(match value {
        AttrValue::Int(v) => {
            AttrValue::Int(if *v == 0 { 1 } else { v.wrapping_neg().wrapping_sub(1) })
        }
        AttrValue::Float(v) => AttrValue::Float(v + 1.5),
        AttrValue::Ints(v) if v.is_empty() => AttrValue::Ints(vec![7]),
        AttrValue::Ints(v) => AttrValue::Ints(v.iter().rev().map(|x| x.wrapping_add(1)).collect()),
        AttrValue::Floats(v) => AttrValue::Floats(v.iter().map(|x| x + 1.5).collect()),
        AttrValue::String(s) => AttrValue::String([s.as_slice(), b"_x"].concat()),
        _ => return None,
    })
}

/// The bytes of a weight with every element changed.
fn changed_data(w: &Weight<'_>) -> Vec<u8> {
    let data = w.data.as_ref();
    match w.dtype {
        DataType::F32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|c| (f32::from_le_bytes(*c) + 1.5).to_le_bytes())
            .collect(),
        DataType::I64 => data
            .as_chunks::<8>()
            .0
            .iter()
            .flat_map(|c| (i64::from_le_bytes(*c).wrapping_add(1)).to_le_bytes())
            .collect(),
        DataType::I32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|c| (i32::from_le_bytes(*c).wrapping_add(1)).to_le_bytes())
            .collect(),
        _ => data.iter().map(|b| b.wrapping_add(1)).collect(),
    }
}

/// Applies a mutation to copies of a graph and its weights; `None` when the mutation changes nothing.
pub(crate) fn apply<'a>(
    g: &Graph,
    w: &[Weight<'a>],
    m: Mutation,
) -> Option<(Graph, Vec<Weight<'a>>)> {
    let (mut g, mut w) = (g.clone(), w.to_vec());
    match m {
        Mutation::Version(n) => g.nodes[n].version = 3,
        Mutation::ExtraReader(n) => {
            let read = g.nodes[n].outputs[0]?;
            let name = format!("extra_reader_{n}");
            let out = u32::try_from(g.values.len()).ok()?;
            let ty = g.values[read as usize].ty.clone();
            g.values.push(crate::model::Value { name: name.clone(), ty });
            g.nodes.push(crate::model::Node {
                name,
                domain: String::new(),
                op_type: "Identity".to_string(),
                overload: String::new(),
                version: 13,
                inputs: vec![Some(read)],
                outputs: vec![Some(out)],
                attributes: Vec::new(),
            });
            g.outputs.push(out);
        }
        Mutation::Attribute(n, a) => {
            let attr = &mut g.nodes[n].attributes[a];
            attr.value = changed(&attr.value)?;
        }
        Mutation::WeightData(i) => {
            let tensor = g.initializers[i].tensor as usize;
            let data = changed_data(&w[tensor]);
            w[tensor].data = Cow::Owned(data);
        }
        Mutation::WeightShape(i) => {
            let init = g.initializers[i];
            let tensor = init.tensor as usize;
            let count: usize = w[tensor].dims.iter().product();
            let dims = if w[tensor].dims.len() == 1 { vec![1, count] } else { vec![count] };
            w[tensor].dims.clone_from(&dims);
            let dtype = w[tensor].dtype;
            let shape =
                SymbolicShape::new(dims.into_iter().map(crate::tensor::Dim::Value).collect())
                    .ok()?;
            g.values[init.value as usize].ty = Some(ValueType { dtype, shape: Some(shape) });
        }
        Mutation::Detach(n, k) => {
            let read = g.nodes[n].inputs[k]?;
            let id = u32::try_from(g.values.len()).ok()?;
            let ty = g.values[read as usize].ty.clone();
            g.values.push(crate::model::Value { name: format!("detached_{n}_{k}"), ty });
            g.inputs.push(id);
            g.nodes[n].inputs[k] = Some(id);
        }
        Mutation::DropInput(n) => {
            g.nodes[n].inputs.pop()?;
        }
        Mutation::Retype(n) => {
            let output = g.nodes[n].outputs[0]?;
            g.values[output as usize].ty.as_mut()?.dtype = DataType::F64;
        }
        Mutation::RetypeBool(n) => {
            let output = g.nodes[n].outputs[0]?;
            g.values[output as usize].ty.as_mut()?.dtype = DataType::Bool;
        }
        Mutation::Expose(n) => {
            let output = g.nodes[n].outputs[0]?;
            g.outputs.push(output);
        }
        Mutation::Twin(n, r, k) => {
            let mut twin = g.nodes[n].clone();
            twin.name = format!("{}_twin", twin.name);
            for (i, slot) in twin.outputs.iter_mut().enumerate() {
                let Some(v) = *slot else { continue };
                let id = u32::try_from(g.values.len()).ok()?;
                let ty = g.values[v as usize].ty.clone();
                g.values.push(crate::model::Value { name: format!("{}_{i}", twin.name), ty });
                *slot = Some(id);
            }
            g.nodes[r].inputs[k] = twin.outputs[0];
            g.nodes.insert(n + 1, twin);
        }
    }
    Some((g, w))
}

/// Fails unless a graph passes the structure check of the load: no node reads a value nothing writes before it.
fn assert_checks(g: &Graph, w: &[Weight<'_>]) {
    let model = crate::model::Model { opsets: Vec::new(), graph: g.clone(), functions: Vec::new() };
    let limits = crate::model::check::GraphLimits::default();
    crate::model::check::check_model(&model, w.len(), &limits)
        .expect("the graph passes its checks");
    for &output in &g.outputs {
        let written = g.inputs.contains(&output)
            || g.initializers.iter().any(|i| i.value == output)
            || g.nodes.iter().any(|n| n.outputs.contains(&Some(output)));
        assert!(written, "graph output {output} is written");
    }
}

/// The fusion count of the operator key `op`, as [`crate::optimize::extended`]'s tests count nodes: the nodes of
/// operator `op`, or `domain.op` outside the standard domain.
pub(crate) fn nodes_of(op: &str) -> impl Fn(&Graph) -> usize + '_ {
    move |g: &Graph| {
        g.nodes
            .iter()
            .filter(|n| {
                let standard =
                    n.domain.is_empty() || n.domain == teseladb_names::ONNX_DOMAIN_STANDARD;
                if standard { n.op_type == op } else { format!("{}.{}", n.domain, n.op_type) == op }
            })
            .count()
    }
}

/// The fusion count of a fusion that only removes nodes: fewer nodes count more.
pub(crate) fn fewer_nodes(g: &Graph) -> usize {
    usize::MAX - g.nodes.len()
}

/// The node a mutation changes (`usize::MAX` for a weight).
fn mutated_node(m: Mutation) -> usize {
    match m {
        Mutation::Version(n)
        | Mutation::ExtraReader(n)
        | Mutation::Attribute(n, _)
        | Mutation::Detach(n, _)
        | Mutation::DropInput(n)
        | Mutation::Retype(n)
        | Mutation::RetypeBool(n)
        | Mutation::Expose(n)
        | Mutation::Twin(n, _, _) => n,
        Mutation::WeightData(_) | Mutation::WeightShape(_) => usize::MAX,
    }
}

/// The operators of a graph's nodes, by name.
fn nodes(g: &Graph) -> Vec<(String, String, i64)> {
    g.nodes.iter().map(|n| (n.name.clone(), n.op_type.clone(), n.version)).collect()
}

/// What the mutations of a graph give.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    /// Mutations the fusion still fuses.
    pub(crate) fused: usize,
    /// Mutations it refuses.
    pub(crate) refused: usize,
}

std::thread_local! {
    /// Whether this thread is already running the copies of a graph: a test helper that sweeps, called on a copy, does
    /// not sweep the copy again.
    static SWEEPING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the thread as sweeping until it drops.
struct SweepGuard(bool);

impl SweepGuard {
    fn enter() -> Self {
        Self(SWEEPING.with(|s| s.replace(true)))
    }
}

impl Drop for SweepGuard {
    fn drop(&mut self) {
        SWEEPING.with(|s| s.set(self.0));
    }
}

/// Runs `optimize` on every mutation of a graph, which it may change in part or not at all: each copy still passes the
/// graph's checks after it. Returns how many copies it changed; none when called on a copy of another sweep.
pub(crate) fn sweep_mutations<'a>(
    g0: &Graph,
    w0: &[Weight<'a>],
    optimize: &dyn Fn(&mut Graph, &mut Vec<Weight<'a>>),
) -> usize {
    let guard = SweepGuard::enter();
    if guard.0 {
        return 0;
    }
    let mut changed = 0;
    for m in mutations(g0) {
        let Some((mut g, mut w)) = apply(g0, w0, m) else { continue };
        let before = nodes(&g);
        eprintln!("MUTATION {} {m:?}", g0.name);
        optimize(&mut g, &mut w);
        assert_checks(&g, &w);
        changed += usize::from(nodes(&g) != before);
    }
    changed
}

/// Runs `fuse` on every mutation of the graph `build` gives, which `fuse` must fuse, as the
/// count `fused` gives a graph (a count that grows as the fusion fuses), and checks the two rules of this module. With several transformers
/// one may change a copy another refuses: then only the first rule is `strict`.
pub(crate) fn check_mutations(
    build: &dyn Fn() -> (Graph, Vec<Weight<'static>>),
    fuse: &dyn Fn(&mut Graph, &mut Vec<Weight<'static>>),
    fused: &dyn Fn(&Graph) -> usize,
    strict: bool,
) -> Outcome {
    let _guard = SweepGuard::enter();
    let (g0, w0) = build();
    let (mut g, mut w) = (g0.clone(), w0.clone());
    fuse(&mut g, &mut w);
    assert!(fused(&g) > fused(&g0), "the original graph fuses");
    assert_checks(&g, &w);
    let mut outcome = Outcome::default();
    for m in mutations(&g0) {
        let Some((mut g, mut w)) = apply(&g0, &w0, m) else { continue };
        let before =
            (nodes(&g), w.iter().map(|x| (x.dims.clone(), x.data.clone())).collect::<Vec<_>>());
        let fused_before = fused(&g);
        eprintln!(
            "MUTATION {} {m:?} {}",
            g0.name,
            g0.nodes.get(mutated_node(m)).map_or("", |n| n.name.as_str())
        );
        fuse(&mut g, &mut w);
        assert_checks(&g, &w);
        if fused(&g) > fused_before {
            outcome.fused += 1;
        } else {
            outcome.refused += 1;
            if !strict {
                continue;
            }
            let after =
                (nodes(&g), w.iter().map(|x| (x.dims.clone(), x.data.clone())).collect::<Vec<_>>());
            assert!(before.0 == after.0, "{m:?}: a graph left unfused keeps its nodes");
            // A fusion may leave a new weight it prepared (the embedding fusion folds a position embedding first).
            assert!(
                after.1.starts_with(&before.1),
                "{m:?}: a graph left unfused keeps its weights"
            );
        }
    }
    outcome
}
