// Origin: 51db6d8a8e077ac1535290c6eee188e69adecdc977a2e7476f977458aec01df2
// Origin: 2d83eeb6e8c9a74fd440f0bec9fa23c28316ae06e150c25dc4b27fc5288206a7
// Origin: e711e2167ceee29284804dffef230f49ea1c9fcafe3f07ddd76afb162ba8cf14
// Origin: 94507bc8e57a3998bee8905ba983683d41e5b80746f8e1d786b59b2feba41d0e
// Origin: 21259012d444add7f35f681eead5ea79fdafbafa69d24978b70877509cd8a1f3
// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! The plan of execution of a graph (026 FR-123, `contracts/graph-runtime.md`, «Plan»), from the original's allocation
//! planner (`allocation_planner.cc`) and sequential plan (`sequential_execution_plan.h`), for the one stream of the
//! CPU, and from the order its graph viewer gives the nodes (`graph_viewer.cc`, `Graph::ReverseDFSFrom`).
//!
//! - The order: a walk up from the nodes whose outputs no node reads, the producers of each node visited before it,
//!   leaving a node once every producer has left; the first one left runs first.
//! - The life of each value: the step that computes it and the last step that reads it, a read from a subgraph of the
//!   node included (the original's implicit inputs).
//! - The buffers: each output of a node gets the buffer of a dead value of the same element size and shape, when one
//!   is free and a node reads the output, or its own; an output of the graph always its own, and the inputs, weights
//!   and values of the graph around never give theirs. A buffer is released after the last step that reads a value
//!   in it.
//!
//! The original also lets an output take the buffer of an input of its own node when the kernel declares it
//! (`MayInplace`); no kernel of the executor declares one, so that branch is not part of it.

use std::collections::{BTreeSet, HashMap};

use crate::model::Graph;
use crate::tensor::{Dim, SymbolicShape};

/// How a value gets its buffer (the original's `AllocKind`, as the CPU's one stream uses it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocKind {
    /// The caller's or the model's: an input of the graph, a weight or a value of the graph around it.
    PreExisting,
    /// A buffer of its own.
    Allocate,
    /// A buffer of its own that outlives the run: an output of the graph.
    AllocateOutput,
    /// The buffer of a value that is dead when it is computed.
    Reuse,
}

/// The plan of one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValuePlan {
    /// How it gets its buffer.
    pub kind: AllocKind,
    /// The value whose buffer it uses: itself unless it reuses another's.
    pub reused_buffer: u32,
    /// The step that computes it; `None` for a value no node computes.
    pub produced_at: Option<usize>,
    /// The last step that reads it; `None` for a value no node reads.
    pub last_read: Option<usize>,
}

/// The plan of execution of a graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionPlan {
    order: Vec<usize>,
    values: Vec<ValuePlan>,
    releases: Vec<Vec<u32>>,
}

/// The values a node reads: its inputs, then the values of this graph its subgraphs read by name.
fn reads(graph: &Graph, node: usize) -> Vec<u32> {
    let n = &graph.nodes[node];
    let mut values: Vec<u32> = n.inputs.iter().flatten().copied().collect();
    let mut names = BTreeSet::new();
    for sub in n.subgraphs() {
        outer_names(sub, &mut names);
    }
    values.extend(names.iter().filter_map(|name| graph.value_id(name)));
    values
}

/// The names of the values `graph` and its subgraphs read from the graphs around it.
fn outer_names(graph: &Graph, names: &mut BTreeSet<String>) {
    let mut inner = BTreeSet::new();
    for node in &graph.nodes {
        for sub in node.subgraphs() {
            outer_names(sub, &mut inner);
        }
    }
    let own = graph.nodes.iter().flat_map(|n| n.inputs.iter().flatten()).chain(&graph.outputs);
    let mut read: BTreeSet<String> =
        own.filter_map(|&v| graph.value(v).map(|x| x.name.clone())).collect();
    read.extend(inner);
    for name in read {
        let Some(v) = graph.value_id(&name) else {
            names.insert(name);
            continue;
        };
        if is_outer(graph, v) {
            names.insert(name);
        }
    }
}

/// Whether value `v` of `graph` comes from the graph around it: no node computes it and it is neither an input nor a
/// weight.
fn is_outer(graph: &Graph, v: u32) -> bool {
    !graph.inputs.contains(&v)
        && !graph.initializers.iter().any(|i| i.value == v)
        && !graph.nodes.iter().any(|n| n.outputs.contains(&Some(v)))
}

/// Whether two shapes are the same before the data: the same rank, and in each dimension the same fixed size or the
/// same name (the original's `SameShape`).
fn same_shape(a: &SymbolicShape, b: &SymbolicShape) -> bool {
    a.rank() == b.rank()
        && a.dims().iter().zip(b.dims()).all(|(x, y)| match (x, y) {
            (Dim::Value(p), Dim::Value(q)) => p == q,
            (Dim::Param(p), Dim::Param(q)) => p == q && !p.is_empty(),
            _ => false,
        })
}

/// The order of the nodes of `graph`: the original's reverse walk from the nodes no node reads (`ReverseDFSFrom` with
/// the comparison by index of its graph viewer).
fn node_order(graph: &Graph, producer: &HashMap<u32, usize>, reads: &[Vec<u32>]) -> Vec<usize> {
    let count = graph.nodes.len();
    let inputs: Vec<BTreeSet<usize>> =
        reads.iter().map(|r| r.iter().filter_map(|v| producer.get(v).copied()).collect()).collect();
    let mut has_consumer = vec![false; count];
    for set in &inputs {
        for &p in set {
            has_consumer[p] = true;
        }
    }
    let mut stack: Vec<(usize, bool)> =
        (0..count).filter(|&n| !has_consumer[n]).map(|n| (n, false)).collect();
    let mut visited = vec![false; count];
    let mut order = Vec::with_capacity(count);
    while let Some((n, leave)) = stack.pop() {
        if leave {
            order.push(n);
            continue;
        }
        if visited[n] {
            continue;
        }
        visited[n] = true;
        stack.push((n, true));
        stack.extend(inputs[n].iter().filter(|&&p| !visited[p]).map(|&p| (p, false)));
    }
    order
}

/// The state of the planner while it walks the nodes (the original's `PlannerImpl`).
struct Planner<'g> {
    graph: &'g Graph,
    values: Vec<ValuePlan>,
    use_count: Vec<usize>,
    /// Whether a node computes the value (the original's definition site).
    defined: Vec<bool>,
    /// Buffers free to take, the one freed last first.
    freelist: Vec<u32>,
}

impl Planner<'_> {
    fn buffer(&self, v: u32) -> u32 {
        self.values[v as usize].reused_buffer
    }

    fn shape(&self, v: u32) -> Option<(usize, &SymbolicShape)> {
        let ty = self.graph.value(v)?.ty.as_ref()?;
        Some((ty.dtype.size(), ty.shape.as_ref()?))
    }

    /// The original's `Reuse`: `reused_for` takes the buffer under `reused`.
    fn reuse(&mut self, reused: u32, reused_for: u32) {
        let original = self.buffer(reused);
        self.values[reused_for as usize].reused_buffer = original;
        self.values[reused_for as usize].kind = AllocKind::Reuse;
        self.use_count[original as usize] += self.use_count[reused_for as usize];
    }

    /// The original's `FindReusableTensor`: a free buffer of the element size and shape of `output`.
    fn find_reusable(&mut self, output: u32) -> Option<u32> {
        let (size, shape) = self.shape(output)?;
        if shape.rank() == 0 {
            return None;
        }
        let position = self.freelist.iter().position(|&free| {
            self.defined[free as usize]
                && self.shape(free).is_some_and(|(s, other)| s == size && same_shape(other, shape))
        })?;
        Some(self.freelist.remove(position))
    }

    /// One use of the buffer under `v` fewer; the last one frees it.
    fn release(&mut self, v: u32) {
        let original = self.buffer(v) as usize;
        self.use_count[original] = self.use_count[original].saturating_sub(1);
        if self.use_count[original] == 0 {
            self.freelist.insert(0, self.buffer(v));
        }
    }
}

impl ExecutionPlan {
    /// The plan of `graph`.
    #[must_use]
    pub fn new(graph: &Graph) -> ExecutionPlan {
        let count = graph.nodes.len();
        let value_count = graph.values.len();
        let reads: Vec<Vec<u32>> = (0..count).map(|n| reads(graph, n)).collect();
        let mut producer = HashMap::new();
        for (n, node) in graph.nodes.iter().enumerate() {
            for &v in node.outputs.iter().flatten() {
                producer.insert(v, n);
            }
        }
        let order = node_order(graph, &producer, &reads);
        let mut planner = Planner {
            graph,
            values: (0..value_count)
                .map(|v| ValuePlan {
                    kind: AllocKind::Allocate,
                    reused_buffer: u32::try_from(v).unwrap_or(u32::MAX),
                    produced_at: None,
                    last_read: None,
                })
                .collect(),
            use_count: vec![0; value_count],
            defined: vec![false; value_count],
            freelist: Vec::new(),
        };
        planner.count_uses(&order, &reads);
        planner.plan_buffers(&order, &reads);
        let releases = deallocation_plan(&planner.values, &order, &reads);
        ExecutionPlan { order, values: planner.values, releases }
    }

    /// The nodes by index, in the order they run.
    #[must_use]
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// The plan of value `v`.
    ///
    /// # Panics
    ///
    /// For a value that is not one of the graph's.
    #[must_use]
    pub fn value(&self, v: u32) -> &ValuePlan {
        &self.values[v as usize]
    }

    /// The value whose buffer `v` uses.
    #[must_use]
    pub fn buffer(&self, v: u32) -> u32 {
        self.values.get(v as usize).map_or(v, |p| p.reused_buffer)
    }

    /// The buffers, by the value that owns them, released after step `step`.
    #[must_use]
    pub fn released_after(&self, step: usize) -> &[u32] {
        self.releases.get(step).map_or(&[], Vec::as_slice)
    }
}

impl Planner<'_> {
    /// The original's `ComputePlanForInputsAndWeights` and `ComputeReuseCount`: what the caller or the model owns is
    /// pre-existing and counts one use more, so that no node frees it; each read and each output counts one use, and
    /// an output of the graph one more for the caller.
    fn count_uses(&mut self, order: &[usize], reads: &[Vec<u32>]) {
        let graph = self.graph;
        let pre_existing = graph
            .inputs
            .iter()
            .chain(graph.initializers.iter().map(|i| &i.value))
            .copied()
            .chain(
                (0..graph.values.len())
                    .filter_map(|v| u32::try_from(v).ok())
                    .filter(|&v| reads.iter().any(|r| r.contains(&v)) && is_outer(graph, v)),
            )
            .collect::<BTreeSet<u32>>();
        for v in pre_existing {
            self.values[v as usize].kind = AllocKind::PreExisting;
            self.use_count[v as usize] += 1;
        }
        for (step, &n) in order.iter().enumerate() {
            for &v in &reads[n] {
                self.use_count[v as usize] += 1;
                self.values[v as usize].last_read = Some(step);
            }
            for &v in graph.nodes[n].outputs.iter().flatten() {
                self.use_count[v as usize] += 1;
                self.defined[v as usize] = true;
                self.values[v as usize].produced_at = Some(step);
            }
        }
        for &v in &graph.outputs {
            self.use_count[v as usize] += 1;
        }
    }

    /// The original's `ComputeSingleStreamReusePlan`.
    fn plan_buffers(&mut self, order: &[usize], reads: &[Vec<u32>]) {
        let graph = self.graph;
        let consumed: BTreeSet<u32> = reads.iter().flatten().copied().collect();
        for &n in order {
            let outputs: Vec<u32> = graph.nodes[n].outputs.iter().flatten().copied().collect();
            for &v in &outputs {
                if graph.outputs.contains(&v) {
                    self.values[v as usize].kind = AllocKind::AllocateOutput;
                } else if let Some(free) =
                    consumed.contains(&v).then(|| self.find_reusable(v)).flatten()
                {
                    self.reuse(free, v);
                } else {
                    self.values[v as usize].kind = AllocKind::Allocate;
                }
            }
            // What is pre-existing counted one use more, so its count never reaches zero here.
            for &v in &reads[n] {
                self.release(v);
            }
            for &v in &outputs {
                self.release(v);
            }
        }
    }
}

/// The original's `GenerateDeallocationPlan`: each buffer of its own is released after the last step that reads a
/// value in it.
fn deallocation_plan(values: &[ValuePlan], order: &[usize], reads: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let mut releases = vec![Vec::new(); order.len()];
    let mut last_consumer: HashMap<u32, usize> = HashMap::new();
    for (step, &n) in order.iter().enumerate().rev() {
        for &v in &reads[n] {
            let origin = values[v as usize].reused_buffer;
            if values[origin as usize].kind == AllocKind::Allocate {
                last_consumer.entry(origin).or_insert(step);
            }
        }
    }
    for (origin, step) in last_consumer {
        releases[step].push(origin);
    }
    for list in &mut releases {
        list.sort_unstable();
    }
    releases
}
