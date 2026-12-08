// Origin: c3e074519432105024bb9c38019b70c5142015bd0e3288835e7214b7363fc6cc
// Origin: 7a06e79f64cf816a0b581422fd19ec2789fb30f783f48581c45ca0b83076446d
// Origin: fc3669bedafd138908398cb6f72ad9e6f16deaad5feda25aa90a3d7444deac5e
// Origin: 6028733df120cd45c9e88a3c88b98b7ba0f4fd91201728036aef97abd9c43964
//! The sequential executor (026 FR-122, FR-123, `contracts/graph-runtime.md`, «Ejecución»), from the original's
//! `SequentialExecutor` (`sequential_executor.cc`), the loop over the steps of its plan (`RunSince` of
//! `stream_execution_context.cc`) and the step that launches a kernel (`execution_steps.cc`), for the one stream of the
//! CPU: one job of a prepared model on its inference thread.
//!
//! 1. The plan of memory of the batch comes from the thread's cache, or is worked out from the shapes of the inputs and
//!    kept there; if the bytes it places do not fit in the memory of the thread, the job fails before any node runs.
//! 2. The frame ([`super::frame`]) reads the inputs and the constants of the model where they lie.
//! 3. Before each node the budget is asked ([`super::budget`]), as the original asks its terminate flag before each
//!    step. The kernel gets its inputs, its outputs, the memory of the thread, the split of its work over the job's
//!    threads and the size of the second-level cache the node read at start (the original's `GetL2CacheSize`); each
//!    reservation it makes, those whose size depends on the data included, is checked against the limit. A kernel
//!    that fails is named as the original names it.
//!    A node with subgraphs (`If`, `Loop`, `Scan`, [`super::controlflow`]) runs them through the same loop (the
//!    original's `utils::ExecuteSubgraph`): each node of a subgraph asks the same budget and reserves from the same
//!    memory, and a subgraph reads by name the values of the graphs around it, innermost first. A subgraph that fails
//!    fails the job with its own failure.
//! 4. A value is given back after the last step that reads it.
//! 5. The outputs of the graph leave the frame, a weight as a copy; an output with a value that is not a finite number
//!    fails the job (FR-069).
//!
//! A job that fails gives back everything it reserved. The outputs of one that ends are still reserved from the
//! memory of the thread: the caller gives them back ([`crate::tensor::Tensor::release`]) once it read them, and the
//! thread is idle again. The original's split of streams over its thread pool is not part of it: the CPU has one
//! stream, and a kernel splits its own work through [`Parallel`].

use std::fmt;

use super::arena::Arena;
use super::budget::{Budget, BudgetExceeded};
use super::frame::ExecutionFrame;
use super::kernel::{KernelContext, KernelError, KernelOutput, Parallel, Subgraphs};
use crate::model::{AttrValue, Graph, Node};
use crate::plan::memory_plan::{PlanCache, PlanError, plan_memory};
use crate::plan::prepare::{PreparedGraphRef, PreparedModel};
use crate::plan::sequence::ExecutionPlan;
use crate::tensor::{DataType, JobMemory, Tensor, TensorError, TensorShape};

/// Why a job fails.
#[derive(Clone, Debug, PartialEq)]
pub enum RunError {
    /// The inputs do not match the graph: their number or the shapes it declares.
    Plan(PlanError),
    /// An input of another element type than the graph declares.
    InputType {
        /// The input, by its position among the inputs of the graph.
        input: usize,
        /// The type the graph declares.
        expected: DataType,
        /// The type given.
        actual: DataType,
    },
    /// The batch does not fit in the memory of the thread; no node ran.
    Memory {
        /// Bytes its values take at once.
        needed: usize,
        /// Bytes the thread has left.
        available: usize,
    },
    /// The budget stopped the job between two nodes.
    Budget(BudgetExceeded),
    /// A kernel failed.
    Kernel {
        /// The operator of the node.
        op: String,
        /// The name of the node.
        node: String,
        /// Why.
        error: KernelError,
    },
    /// An output of the graph no node produced.
    MissingOutput {
        /// The name of the output.
        output: String,
    },
    /// A copy of an output that does not fit in the memory of the thread.
    Output {
        /// The name of the output.
        output: String,
        /// Why.
        error: TensorError,
    },
    /// An output with a value that is not a finite number.
    NonFinite {
        /// The name of the output.
        output: String,
        /// The first such element.
        index: usize,
    },
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Plan(e) => write!(f, "{e}"),
            RunError::InputType { input, expected, actual } => {
                write!(f, "input {input} is of type {actual} and the graph declares {expected}")
            }
            RunError::Memory { needed, available } => write!(
                f,
                "the batch needs {needed} bytes and the inference thread has {available} left"
            ),
            RunError::Budget(e) => write!(f, "{e}"),
            RunError::Kernel { op, node, error } => write!(
                f,
                "Non-zero status code returned while running {op} node. Name:'{node}' Status Message: {error}"
            ),
            RunError::MissingOutput { output } => write!(f, "no node produced output '{output}'"),
            RunError::Output { output, error } => write!(f, "output '{output}': {error}"),
            RunError::NonFinite { output, index } => {
                write!(
                    f,
                    "output '{output}' has a value that is not a finite number at element {index}"
                )
            }
        }
    }
}

impl std::error::Error for RunError {}

impl From<BudgetExceeded> for RunError {
    fn from(e: BudgetExceeded) -> RunError {
        RunError::Budget(e)
    }
}

/// One job: its inputs and what its inference thread lends it.
pub struct Job<'j, 'b> {
    /// The inputs, in the order of the inputs of the graph; the frame reads them where they lie.
    pub inputs: &'j [Tensor<'j>],
    /// The memory of the thread.
    pub arena: &'j mut Arena,
    /// The plans of memory the thread keeps for the model.
    pub plans: &'j mut PlanCache,
    /// The budget of the job.
    pub budget: &'j mut Budget<'b>,
    /// The split of the kernels' work over the job's threads.
    pub parallel: &'j dyn Parallel,
    /// The size of the second-level cache the node read at start, 0 when it read none.
    pub l2_cache_size: usize,
}

/// The plan of a graph and of the subgraphs of its nodes, worked out once.
#[derive(Debug)]
struct GraphPlan {
    plan: ExecutionPlan,
    /// By step, the values computed in the graph that die after it: read last there, or never read, and not an output.
    frees: Vec<Vec<u32>>,
    /// The values the graph reads from the graphs around it: no node computes them and they are neither inputs nor
    /// weights (the original's implicit inputs).
    outer: Vec<u32>,
    /// By node, the plans of its subgraphs in the order of its attributes.
    subgraphs: Vec<Vec<GraphPlan>>,
}

impl GraphPlan {
    fn new(graph: &Graph) -> GraphPlan {
        let plan = ExecutionPlan::new(graph);
        let frees = frees(graph, &plan);
        let outer = (0..graph.values.len() as u32).filter(|&v| is_outer(graph, v)).collect();
        let subgraphs =
            graph.nodes.iter().map(|n| n.subgraphs().map(GraphPlan::new).collect()).collect();
        GraphPlan { plan, frees, outer, subgraphs }
    }
}

/// Whether value `v` of `graph` comes from the graph around it.
fn is_outer(graph: &Graph, v: u32) -> bool {
    !graph.inputs.contains(&v)
        && !graph.initializers.iter().any(|i| i.value == v)
        && !graph.nodes.iter().any(|n| n.outputs.contains(&Some(v)))
}

/// The graphs around a subgraph that runs, innermost first: each with the values of its run, which the subgraph reads by
/// name (the original's outer scope).
struct Outer<'o> {
    graph: &'o Graph,
    frame: &'o ExecutionFrame<'o>,
    parent: Option<&'o Outer<'o>>,
}

impl<'o> Outer<'o> {
    /// The value of name `name` in the innermost graph around that has it.
    fn find(&self, name: &str) -> Option<&'o Tensor<'o>> {
        let here = self.graph.value_id(name).and_then(|v| self.frame.value(v));
        here.or_else(|| self.parent.and_then(|p| p.find(name)))
    }
}

/// The executor of a prepared model: its plans of execution, worked out once, and the values each step gives back.
/// The inference threads share it.
#[derive(Debug)]
pub struct SequentialExecutor<'m, 'w> {
    model: &'m PreparedModel<'w>,
    root: GraphPlan,
}

/// The values of `graph` computed by its nodes that die after each step of `plan`.
fn frees(graph: &Graph, plan: &ExecutionPlan) -> Vec<Vec<u32>> {
    let mut frees = vec![Vec::new(); plan.order().len()];
    for node in &graph.nodes {
        for &v in node.outputs.iter().flatten() {
            if graph.outputs.contains(&v) {
                continue;
            }
            let p = plan.value(v);
            if let Some(step) = p.last_read.or(p.produced_at)
                && let Some(list) = frees.get_mut(step)
            {
                list.push(v);
            }
        }
    }
    frees
}

/// Gives back every output taken so far and empties the frame.
fn give_back(
    outputs: Vec<Tensor<'static>>,
    frame: &mut ExecutionFrame<'_>,
    memory: &mut JobMemory,
) {
    for t in outputs {
        t.release(memory);
    }
    frame.release_all(memory);
}

/// The first element of `t` that is not a finite number, for a floating-point tensor.
fn first_non_finite(t: &Tensor<'_>) -> Option<usize> {
    match t.dtype() {
        DataType::F32 => t.as_slice::<f32>().ok()?.iter().position(|v| !v.is_finite()),
        DataType::F64 => t.as_slice::<f64>().ok()?.iter().position(|v| !v.is_finite()),
        _ => None,
    }
}

/// What every node of one job shares: the model, the split over the job's threads and the size of the cache.
struct Shared<'s, 'w> {
    model: &'s PreparedModel<'w>,
    parallel: &'s dyn Parallel,
    l2_cache_size: usize,
}

/// One graph of the model as it runs: the graph, its kernels and its plan.
#[derive(Clone, Copy)]
struct Level<'l> {
    graph: &'l Graph,
    kernels: PreparedGraphRef<'l>,
    plan: &'l GraphPlan,
}

impl<'m, 'w> SequentialExecutor<'m, 'w> {
    /// The executor of `model`.
    #[must_use]
    pub fn new(model: &'m PreparedModel<'w>) -> SequentialExecutor<'m, 'w> {
        SequentialExecutor { model, root: GraphPlan::new(model.graph()) }
    }

    /// The plan of execution of the main graph.
    #[must_use]
    pub fn plan(&self) -> &ExecutionPlan {
        &self.root.plan
    }

    /// The name of value `v`.
    fn name(&self, v: u32) -> String {
        self.model.graph().value(v).map_or_else(|| v.to_string(), |x| x.name.clone())
    }

    /// Checks the inputs against the graph and the plan of memory of the batch against the memory of the thread.
    fn check_batch(&self, job: &mut Job<'_, '_>) -> Result<(), RunError> {
        let graph = self.model.graph();
        for (input, (&v, t)) in graph.inputs.iter().zip(job.inputs).enumerate() {
            if let Some(ty) = graph.value(v).and_then(|x| x.ty.as_ref())
                && ty.dtype != t.dtype()
            {
                return Err(RunError::InputType { input, expected: ty.dtype, actual: t.dtype() });
            }
        }
        let shapes: Vec<TensorShape> = job.inputs.iter().map(|t| *t.shape()).collect();
        let available = job.arena.available();
        let frame_plan = job
            .plans
            .get_or_plan(&shapes, || plan_memory(graph, &self.root.plan, &shapes))
            .map_err(|e| match e {
                // A value whose bytes pass the address space with the sizes of the batch is a batch that does not fit.
                PlanError::Overflow { .. } => RunError::Memory { needed: usize::MAX, available },
                e => RunError::Plan(e),
            })?;
        let needed = frame_plan.pattern().peak_size();
        job.arena
            .fits(needed)
            .map_err(|_| RunError::Memory { needed, available: job.arena.available() })
    }

    /// Runs one job on the thread that calls it.
    ///
    /// # Errors
    ///
    /// [`RunError`]: inputs that do not match the graph or a batch that does not fit, before any node runs; the
    /// budget or a kernel that fails, between two nodes, those of the subgraphs included; an output missing or not
    /// finite at the end. Everything the job reserved is given back then.
    pub fn execute(&self, mut job: Job<'_, '_>) -> Result<Vec<Tensor<'static>>, RunError> {
        self.check_batch(&mut job)?;
        let graph = self.model.graph();
        let mut frame = ExecutionFrame::new(graph.values.len());
        for (&v, t) in graph.inputs.iter().zip(job.inputs) {
            frame.feed(v, t);
        }
        for init in &graph.initializers {
            if let Some(t) = self.model.constant(init.value) {
                frame.feed(init.value, t);
            }
        }
        let shared =
            Shared { model: self.model, parallel: job.parallel, l2_cache_size: job.l2_cache_size };
        let level = Level { graph, kernels: self.model.prepared_graph().view(), plan: &self.root };
        let memory = job.arena.memory();
        shared.run_steps(level, &mut frame, None, job.budget, memory)?;
        let mut outputs = Vec::with_capacity(graph.outputs.len());
        for &v in &graph.outputs {
            let output = || self.name(v);
            let checked = match frame.take(v, memory) {
                Ok(Some(t)) => match first_non_finite(&t) {
                    None => Ok(t),
                    Some(index) => {
                        t.release(memory);
                        Err(RunError::NonFinite { output: output(), index })
                    }
                },
                Ok(None) => Err(RunError::MissingOutput { output: output() }),
                Err(error) => Err(RunError::Output { output: output(), error }),
            };
            match checked {
                Ok(t) => outputs.push(t),
                Err(e) => {
                    give_back(outputs, &mut frame, memory);
                    return Err(e);
                }
            }
        }
        frame.release_all(memory);
        Ok(outputs)
    }
}

impl Shared<'_, '_> {
    /// Runs the steps of `level` over `frame`, asking the budget before each node; a value is given back after the last
    /// step that reads it. On failure the frame is emptied.
    fn run_steps(
        &self,
        level: Level<'_>,
        frame: &mut ExecutionFrame<'_>,
        outer: Option<&Outer<'_>>,
        budget: &mut Budget<'_>,
        memory: &mut JobMemory,
    ) -> Result<(), RunError> {
        for (step, &n) in level.plan.plan.order().iter().enumerate() {
            let run = budget
                .before_node()
                .map_err(RunError::from)
                .and_then(|()| self.run_node(level, n, frame, outer, budget, memory));
            if let Err(e) = run {
                frame.release_all(memory);
                return Err(e);
            }
            for &v in level.plan.frees.get(step).map_or(&[][..], Vec::as_slice) {
                frame.release(v, memory);
            }
        }
        Ok(())
    }

    /// Runs node `n` of `level`: its kernel computes its outputs into the frame, running the node's subgraphs when it
    /// has them. A subgraph that fails fails the job with its own failure.
    fn run_node(
        &self,
        level: Level<'_>,
        n: usize,
        frame: &mut ExecutionFrame<'_>,
        outer: Option<&Outer<'_>>,
        budget: &mut Budget<'_>,
        memory: &mut JobMemory,
    ) -> Result<(), RunError> {
        let graph = level.graph;
        let node = &graph.nodes[n];
        let failed = |error: KernelError| RunError::Kernel {
            op: node.op_type.clone(),
            node: node.name.clone(),
            error,
        };
        let kernel = level
            .kernels
            .kernel(n)
            .ok_or_else(|| failed(KernelError::Invalid("the node has no kernel".into())))?;
        let mut slots: Vec<KernelOutput> = node
            .outputs
            .iter()
            .map(|v| {
                v.and_then(|v| graph.value(v))
                    .and_then(|x| x.ty.as_ref())
                    .map_or_else(KernelOutput::unused, |ty| KernelOutput::new(ty.dtype))
            })
            .collect();
        let computed = {
            let frame: &ExecutionFrame<'_> = frame;
            let inputs: Vec<Option<&Tensor<'_>>> =
                node.inputs.iter().map(|v| v.and_then(|v| frame.value(v))).collect();
            let here = Outer { graph, frame, parent: outer };
            let mut subgraphs = NodeSubgraphs {
                shared: self,
                node,
                kernels: level.kernels.subgraphs(n).collect(),
                plans: level.plan.subgraphs.get(n).map_or(&[][..], Vec::as_slice),
                outer: &here,
                budget,
            };
            let mut ctx = KernelContext::new(node, &inputs, &mut slots, memory, self.parallel)
                .with_l2_cache_size(self.l2_cache_size);
            if !subgraphs.plans.is_empty() {
                ctx = ctx.with_subgraphs(&mut subgraphs);
            }
            kernel.compute(&mut ctx)
        };
        if let Err(error) = computed {
            for slot in &mut slots {
                if let Some(t) = slot.take() {
                    t.release(memory);
                }
            }
            return Err(match error {
                KernelError::Subgraph(inner) => *inner,
                other => failed(other),
            });
        }
        for (v, slot) in node.outputs.iter().zip(&mut slots) {
            match (v, slot.take()) {
                (Some(v), Some(t)) => frame.set_computed(*v, t, memory),
                (None, Some(t)) => t.release(memory),
                (_, None) => {}
            }
        }
        Ok(())
    }

    /// Runs `level`, a subgraph, once with `feeds` as its inputs, inside the graphs `outer`; its outputs leave its frame,
    /// a value it does not compute (an input, a weight or a value around it) as a copy.
    fn run_subgraph(
        &self,
        level: Level<'_>,
        feeds: &[&Tensor<'_>],
        outer: &Outer<'_>,
        budget: &mut Budget<'_>,
        memory: &mut JobMemory,
    ) -> Result<Vec<Tensor<'static>>, RunError> {
        let graph = level.graph;
        let mut frame = ExecutionFrame::new(graph.values.len());
        for init in &graph.initializers {
            if let Some(t) = self.model.constant_at(init.tensor) {
                frame.feed(init.value, t);
            }
        }
        for (&v, t) in graph.inputs.iter().zip(feeds) {
            frame.feed(v, t);
        }
        for &v in &level.plan.outer {
            if let Some(t) = graph.value(v).and_then(|x| outer.find(&x.name)) {
                frame.feed(v, t);
            }
        }
        self.run_steps(level, &mut frame, Some(outer), budget, memory)?;
        let mut outputs = Vec::with_capacity(graph.outputs.len());
        for &v in &graph.outputs {
            let name = || graph.value(v).map_or_else(|| v.to_string(), |x| x.name.clone());
            let taken = match frame.take(v, memory) {
                Ok(Some(t)) => Ok(t),
                Ok(None) => Err(RunError::MissingOutput { output: name() }),
                Err(error) => Err(RunError::Output { output: name(), error }),
            };
            match taken {
                Ok(t) => outputs.push(t),
                Err(e) => {
                    give_back(outputs, &mut frame, memory);
                    return Err(e);
                }
            }
        }
        frame.release_all(memory);
        Ok(outputs)
    }
}

/// The subgraphs of one node as it runs, with what its job lends them.
struct NodeSubgraphs<'n, 's, 'w, 'b> {
    shared: &'n Shared<'s, 'w>,
    node: &'n Node,
    kernels: Vec<PreparedGraphRef<'n>>,
    plans: &'n [GraphPlan],
    outer: &'n Outer<'n>,
    budget: &'n mut Budget<'b>,
}

impl Subgraphs for NodeSubgraphs<'_, '_, '_, '_> {
    fn run(
        &mut self,
        attribute: &str,
        feeds: &[&Tensor<'_>],
        memory: &mut JobMemory,
    ) -> Result<Vec<Tensor<'static>>, KernelError> {
        let missing = || KernelError::MissingAttribute { name: attribute.to_string() };
        let index = subgraph_index(self.node, attribute).ok_or_else(missing)?;
        let graph = self.node.subgraphs().nth(index).ok_or_else(missing)?;
        let (Some(&kernels), Some(plan)) = (self.kernels.get(index), self.plans.get(index)) else {
            return Err(missing());
        };
        if feeds.len() != graph.inputs.len() {
            return Err(KernelError::Invalid(format!(
                "the subgraph of '{attribute}' has {} inputs and was given {}",
                graph.inputs.len(),
                feeds.len()
            )));
        }
        let level = Level { graph, kernels, plan };
        self.shared
            .run_subgraph(level, feeds, self.outer, self.budget, memory)
            .map_err(|e| KernelError::Subgraph(Box::new(e)))
    }
}

/// The position of the subgraph of attribute `attribute` among the subgraphs of `node`, a graph attribute.
fn subgraph_index(node: &Node, attribute: &str) -> Option<usize> {
    let mut index = 0;
    for a in &node.attributes {
        match &a.value {
            AttrValue::Graph(_) if a.name == attribute => return Some(index),
            AttrValue::Graph(_) => index += 1,
            AttrValue::Graphs(gs) => index += gs.len(),
            _ => {}
        }
    }
    None
}
